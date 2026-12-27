//! One consent decision and one publication transaction for a typed graph.
use super::*;
use crate::{
    AppState,
    models::{
        assistant_agent::COLLECTION_NAME as AGENTS,
        ownership_transfer::{
            Handover, HandoverAction, HandoverItem, HandoverReceipt,
            PENDING_COLLECTION_NAME as PENDING, PendingTransfer, ReconnectGrant, ReconnectSlot,
        },
        trigger::COLLECTION_NAME as TRIGGERS,
    },
    services::{
        audit_service::{self, AuditActor},
        coordination_service::{LeaseStore, LeaseToken, cluster_lease_runtime},
        erasure_admission, feature_flag_service as flags, security_readiness_service as readiness,
        service_history::transaction::{self, Transaction},
    },
};
use std::collections::{BTreeMap, BTreeSet};

const CAP: usize = 96;
const DISABLED: &str = "Transfer of this kind is unavailable.";
fn busy() -> AppError {
    AppError::Conflict("The resource or its credential is busy. Retry the transfer shortly".into())
}

fn stale() -> AppError {
    AppError::Conflict("The handover changed. Review a fresh preview.".into())
}
fn oversized() -> AppError {
    AppError::ValidationError("Select up to 96 items per handover.".into())
}
pub(crate) async fn gate(db: &Database, owner: &str) -> AppResult<()> {
    if !flags::personal_flag_enabled(db, owner, flags::COMBINED_OFFER).await? {
        return Err(AppError::Forbidden("Handovers are unavailable.".into()));
    }
    readiness::require_serving(db, flags::COMBINED_OFFER).await
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub new_owner_user_id: String,
    pub specialists: BTreeMap<String, bool>,
    #[serde(default)]
    pub connections: BTreeSet<String>,
    #[serde(default)]
    pub channel_bots: BTreeSet<String>,
    #[serde(default)]
    pub automations: BTreeSet<String>,
    #[serde(default)]
    pub exclude: BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Offer {
    pub preview_id: String,
    pub expected_version: String,
    pub request_id: String,
}

#[derive(Serialize, Debug, utoipa::ToSchema)]
pub(crate) struct Summary {
    counts: BTreeMap<String, u32>,
    has_required_actions: bool,
}

pub(crate) fn summary(row: &PendingTransfer) -> Option<Summary> {
    let h = row.handover.as_ref()?;
    Some(Summary {
        counts: h.counts.clone(),
        has_required_actions: h.has_required_actions,
    })
}

#[derive(Serialize, Debug, utoipa::ToSchema)]
pub(crate) struct Item {
    slot: String,
    kind: String,
    name: String,
    selected: bool,
    parents: Vec<String>,
    blockers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    specialist: Option<specialist::Manifest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    automation: Option<automation::Manifest>,
}

#[derive(Serialize, Debug, utoipa::ToSchema)]
pub(crate) struct Action {
    #[serde(skip_serializing_if = "Option::is_none")]
    resolved: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    href: Option<String>,
    slot: String,
    slug: Option<String>,
    action: String,
    affected: Vec<String>,
}
impl From<&HandoverAction> for Action {
    fn from(a: &HandoverAction) -> Self {
        Self {
            slot: a.slot.clone(),
            resolved: None,
            href: None,
            slug: a.slug.clone(),
            action: a.action.clone(),
            affected: a.affected.clone(),
        }
    }
}

#[derive(Serialize, Debug, utoipa::ToSchema)]
pub(crate) struct Manifest {
    pub preview_id: String,
    pub version: String,
    pub items: Vec<Item>,
    pub checklist: Vec<Action>,
    pub blockers: Vec<String>,
    pub blocked: bool,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct Receipt {
    pub invitation_id: String,
    pub items: Vec<Mapping>,
    pub checklist: Vec<Action>,
}
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct Mapping {
    slot: String,
    kind: String,
    destination_id: Option<String>,
}
pub(crate) fn receipt(row: &OwnershipTransfer) -> Option<Receipt> {
    let data = row.handover.as_ref()?;
    Some(Receipt {
        invitation_id: row.invitation_id.clone()?,
        items: data
            .items
            .iter()
            .map(|i| Mapping {
                slot: i.slot.clone(),
                kind: i.kind.clone(),
                destination_id: i.destination_id.clone(),
            })
            .collect(),
        checklist: data.checklist.iter().map(Action::from).collect(),
    })
}

#[derive(Default)]
pub(super) struct Mappings {
    pub(super) invitation: Option<String>,
    pub(super) specialists: HashMap<String, String>,
    pub(super) connections: HashMap<String, String>,
}
#[derive(Default)]
struct Graph {
    standalone_links: HashMap<String, crate::models::nyxbot_channel::NyxbotChannel>,
    reconnect: Vec<ReconnectSlot>,
    reviews: Vec<TransferPreview>,
    items: Vec<HandoverItem>,
    display: Vec<Item>,
    blockers: Vec<String>,
    actions: Vec<HandoverAction>,
    version: String,
}

fn slot(kind: &str, id: &str) -> String {
    format!("{kind}:{id}")
}

fn opaque_bot(preview_id: &str, id: &str) -> String {
    let digest = Sha256::digest(format!("handover-bot:{preview_id}:{id}").as_bytes());
    format!("channel_bot:{}", hex::encode(digest))
}

pub(super) fn opaque_connection(preview_id: &str, id: &str) -> String {
    let digest = Sha256::digest(format!("handover-connection:{preview_id}:{id}").as_bytes());
    format!("connection:{}", hex::encode(digest))
}

impl Graph {
    fn blocked(&self) -> bool {
        !self.blockers.is_empty()
            || self
                .display
                .iter()
                .any(|r| r.selected && !r.blockers.is_empty())
    }
    fn check(&self, row: &PendingTransfer) -> AppResult<()> {
        if self.version != row.preview_version {
            return Err(stale());
        }
        if let Some(reason) = self.blockers.first().or_else(|| {
            self.display
                .iter()
                .filter(|i| i.selected)
                .flat_map(|i| &i.blockers)
                .next()
        }) {
            return Err(AppError::Conflict(reason.clone()));
        }
        Ok(())
    }
    fn action(&mut self, slot: String, slug: Option<String>, action: &str, affected: String) {
        if let Some(a) = self
            .actions
            .iter_mut()
            .find(|a| a.slot == slot && a.action == action)
        {
            if !a.affected.contains(&affected) {
                a.affected.push(affected)
            }
        } else {
            self.actions.push(HandoverAction {
                slot,
                slug,
                action: action.into(),
                affected: vec![affected],
            });
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        review: &TransferPreview,
        selected: bool,
        parents: Vec<String>,
        blockers: Vec<String>,
        memory: Option<bool>,
        name: String,
    ) -> AppResult<()> {
        let kind = review.kind.name();
        let slot = slot(kind, &review.resource_id);
        if selected {
            self.items.push(HandoverItem {
                slot: slot.clone(),
                kind: kind.into(),
                source_id: review.resource_id.clone(),
                version: review.version.clone(),
                include_memory: memory,
                destination_id: None,
            });
            if self.items.len() > CAP {
                return Err(oversized());
            }
        }
        self.display.push(Item {
            slot,
            kind: kind.into(),
            name,
            selected,
            parents,
            blockers,
            specialist: review.specialist.clone(),
            automation: review.automation.clone(),
        });
        Ok(())
    }
    fn recipient_actions(&self, preview_id: &str, reviewed: &Graph) -> Vec<HandoverAction> {
        self.actions
            .iter()
            .filter(|a| a.action != "link_bot")
            .filter_map(|a| {
                let mut action = a.clone();
                if action.action == "connect_bot" {
                    action.slot = opaque_bot(preview_id, a.slot.strip_prefix("channel_bot:")?);
                }
                if let Some(id) = a.slot.strip_prefix("connection:") {
                    action.affected.retain(|affected| {
                        !reviewed.reviews.iter().any(|r| {
                            slot("specialist", &r.resource_id) == *affected
                                && r.specialist
                                    .as_ref()
                                    .is_some_and(|plan| specialist::kept_connection(plan, id))
                        })
                    });
                    if action.affected.is_empty() && !a.affected.is_empty() {
                        return None;
                    }
                    action.slot = opaque_connection(preview_id, id);
                }
                Some(action)
            })
            .collect()
    }

    // Only test exact referenced grants. The list summary never enumerates
    // destination inventory or stores the source connection identifiers.
    async fn requires_setup(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        dest: &str,
    ) -> AppResult<bool> {
        for action in self.actions.iter().filter(|a| a.action != "link_bot") {
            let Some(id) = action.slot.strip_prefix("connection:") else {
                return Ok(true);
            };
            if action
                .affected
                .iter()
                .any(|slot| !slot.starts_with("specialist:"))
            {
                return Ok(true);
            }
            let Some(service) = db
                .collection::<crate::models::user_service::UserService>(USER_SERVICES)
                .find_one(doc! {"_id":id,"user_id":dest,"is_active":true})
                .session(&mut *tx)
                .await?
            else {
                return Ok(true);
            };
            if !specialist::eligible(db, tx, &service).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn routes_to_retire(&self) -> u64 {
        let standalone: u64 = self
            .reviews
            .iter()
            .filter(|r| r.kind == ResourceKind::ChannelBot)
            .map(|r| r.routes_to_retire)
            .sum();
        self.reviews
            .iter()
            .filter_map(|r| r.specialist.as_ref())
            .flat_map(|s| &s.bots)
            .filter(|b| {
                self.items
                    .iter()
                    .any(|i| i.kind == "channel_bot" && i.source_id == b.id)
            })
            .map(|b| b.routes_to_retire)
            .sum::<u64>()
            + standalone
    }

    fn manifest(mut self, id: String, recipient: bool) -> Manifest {
        let blocked = self.blocked();
        if recipient {
            self.display.retain(|i| i.selected);
            self.actions = self.recipient_actions(&id, &self);
        }
        for item in &mut self.display {
            if let Some(plan) = &mut item.specialist {
                specialist::show_selected_grants(
                    plan,
                    &self.items,
                    recipient.then_some(id.as_str()),
                );
            }
        }
        Manifest {
            preview_id: id,
            version: self.version,
            items: self.display,
            checklist: self.actions.iter().map(Action::from).collect(),
            blockers: self.blockers,
            blocked,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Choice {
    pub kind: String,
    pub id: String,
    pub name: String,
}
pub(crate) async fn inventory(db: &Database, owner: &str) -> AppResult<Vec<Choice>> {
    gate(db, owner).await?;
    let mut items = Vec::new();
    for (kind, coll, filter, key) in [
        (
            "specialist",
            AGENTS,
            doc! {"kind":"specialist","destroyed_at":null},
            "name",
        ),
        (
            "connection",
            USER_SERVICES,
            doc! {"is_active":true,"deleted_at":null},
            "slug",
        ),
        (
            "automation",
            TRIGGERS,
            doc! {"delivery.type":"assistant"},
            "label",
        ),
    ] {
        let mut filter = filter;
        filter.insert("user_id", owner);
        let mut cursor = db
            .collection::<Document>(coll)
            .find(filter)
            .projection(doc! {"_id":1,key:1})
            .sort(doc! {key:1,"_id":1})
            .await?;
        while let Some(row) = cursor.try_next().await? {
            items.push(Choice {
                kind: kind.into(),
                id: row.get_str("_id").map_err(|_| stale())?.into(),
                name: row.get_str(key).unwrap_or_default().into(),
            });
        }
    }
    Ok(items)
}

fn enabled(result: AppResult<()>) -> AppResult<bool> {
    match result {
        Ok(()) => Ok(true),
        Err(AppError::Forbidden(_) | AppError::SecurityReadinessUnavailable) => Ok(false),
        Err(e) => Err(e),
    }
}

async fn inspect_graph(
    state: &AppState,
    tx: &mut ClientSession,
    row: &PendingTransfer,
    leases: &[LeaseToken],
) -> AppResult<Graph> {
    let db = &state.db;
    let owner = &row.previous_owner_user_id;
    let actor = &row.actor_user_id;
    let dest = &row.new_owner_user_id;
    let data = row.handover.as_ref().ok_or_else(stale)?;
    if data.takeover.is_some() {
        takeover::fence(db, tx, row).await?;
        if data.specialists.values().any(|memory| !memory) {
            return Err(stale());
        }
    } else {
        if actor != owner {
            return Err(stale());
        }
        gate(db, owner).await?;
        access::authorize(
            db,
            tx,
            owner,
            None,
            owner,
            false,
            access::OwnershipPlatformAccess::Absent,
        )
        .await?;
    }
    let mut graph = Graph::default();
    let mut granted = BTreeMap::<String, Vec<String>>::new();
    let mut automations: BTreeSet<_> = data.automations.iter().cloned().collect();
    let mut connections: BTreeSet<_> = data.connections.iter().cloned().collect();
    let mut dependencies = Vec::new();
    let specialist_enabled = enabled(specialist::gate(db, actor).await)?;
    for (id, memory) in &data.specialists {
        let options = specialist::Options {
            takeover: data.takeover.is_some(),
            memory: Some(*memory),
            handover_exclusions: Some(
                data.exclude
                    .iter()
                    .filter_map(|s| s.strip_prefix("channel_bot:").map(str::to_owned))
                    .collect(),
            ),
            ..Default::default()
        };
        let owned = db
            .collection::<Document>(AGENTS)
            .find_one(doc! {"_id":id,"user_id":owner,"kind":"specialist","destroyed_at":null})
            .projection(doc! {"_id":1})
            .session(&mut *tx)
            .await?;
        if owned.is_none() {
            return Err(stale());
        }
        let mut r = Box::pin(inspect(
            db,
            tx,
            None,
            ResourceKind::Specialist,
            id,
            dest,
            None,
            &options,
            leases,
        ))
        .await?;
        let plan = r.specialist.as_ref().ok_or_else(stale)?;
        let parent = slot("specialist", id);
        for grant in &plan.source.grants.service_ids {
            granted
                .entry(grant.clone())
                .or_default()
                .push(parent.clone());
            connections.insert(grant.clone());
        }
        if !specialist_enabled {
            r.blockers.push(DISABLED.into());
        }
        for bot in &plan.bots {
            let key = slot("channel_bot", &bot.id);
            let excluded = data.exclude.contains(&key);
            let selected = !excluded && !bot.setup_only;
            let mut blockers = bot.blockers.clone();
            if bot.setup_only && !excluded {
                graph.action(key.clone(), None, "connect_bot", parent.clone());
                blockers = vec![takeover::OAUTH_BOT.into()];
            } else if selected {
                graph.action(key.clone(), None, "verify_bot", parent.clone());
            } else {
                graph.action(key.clone(), None, "link_bot", parent.clone());
            }
            graph.push(
                &bot.asset,
                selected,
                vec![parent.clone()],
                blockers,
                None,
                bot.label.clone(),
            )?;
        }
        graph.push(
            &r,
            true,
            vec![],
            r.blockers.clone(),
            Some(*memory),
            r.name.clone(),
        )?;
        graph.reviews.push(r);
    }
    let specialist_ids: Vec<_> = data.specialists.keys().collect();
    let mut cursor=db.collection::<Document>(TRIGGERS)
        .find(doc!{"user_id":owner,"delivery.type":"assistant","delivery.agent_id":{"$in":specialist_ids}})
        .projection(doc!{"_id":1}).limit((CAP+data.exclude.len()+1) as i64).session(&mut *tx).await?;
    while cursor.advance(&mut *tx).await? {
        automations.insert(
            cursor
                .deserialize_current()?
                .get_str("_id")
                .map_err(|_| stale())?
                .to_owned(),
        );
    }
    if data.takeover.is_some() {
        for id in &data.channel_bots {
            let key = slot("channel_bot", id);
            if graph.display.iter().any(|item| item.slot == key) {
                continue;
            }
            let bot = db
                .collection::<Document>(BOTS)
                .find_one(doc! {"_id":id,"is_active":true,"user_id":owner})
                .projection(doc! {"platform":1,"ownership_version":1})
                .session(&mut *tx)
                .await?
                .ok_or_else(stale)?;
            let mut selected = !data.exclude.contains(&key);
            let mut review = Box::pin(inspect(
                db,
                tx,
                None,
                ResourceKind::ChannelBot,
                id,
                dest,
                None,
                &Default::default(),
                leases,
            ))
            .await?;
            if review.previous_owner_user_id != *owner {
                return Err(stale());
            }
            if selected
                && takeover::personal_oauth(bot.get_str("platform").map_err(|_| stale())?, &review)
            {
                selected = false;
                review.blockers = vec![takeover::OAUTH_BOT.into()];
                graph.actions.push(HandoverAction {
                    slot: key.clone(),
                    slug: None,
                    action: "connect_bot".into(),
                    affected: vec![],
                });
            } else if selected {
                crate::services::platform_bot_authority::refuse_platform_bot(db, id).await?;
                match takeover::standalone_assignment(
                    db,
                    tx,
                    owner,
                    id,
                    bot.get_i64("ownership_version").unwrap_or_default(),
                )
                .await?
                {
                    takeover::Assignment::Incomplete => {
                        selected = false;
                        review.blockers = vec![takeover::INCOMPLETE_BOT.into()];
                    }
                    takeover::Assignment::Unassigned => {}
                    takeover::Assignment::Active(link) => {
                        let binding = serde_json::to_vec(&(
                            &review.version,
                            &link.id,
                            &link.agent_id,
                            &link.route_id,
                            &link.transport,
                            link.execution_policy_revision,
                        ))
                        .map_err(|_| stale())?;
                        review.version = hex::encode(Sha256::digest(binding));
                        graph.standalone_links.insert(id.clone(), *link);
                    }
                }
            }
            if selected {
                graph.action(key.clone(), None, "verify_bot", key);
            }
            graph.push(
                &review,
                selected,
                vec![],
                review.blockers.clone(),
                None,
                review.name.clone(),
            )?;
            if selected {
                graph.reviews.push(review);
            }
        }
    }
    let connection_enabled = enabled(connection::require_enabled(db, actor).await)?;
    let mut moved = BTreeSet::new();
    for id in connections {
        let key = slot("connection", &id);
        let parents = granted.remove(&id).unwrap_or_default();
        let explicit = data.connections.contains(&id);
        let own = db
            .collection::<Document>(USER_SERVICES)
            .find_one(doc! {"_id":&id,"user_id":owner,"is_active":true})
            .projection(doc! {"slug":1})
            .session(&mut *tx)
            .await?;
        if own.is_none() {
            if explicit {
                return Err(stale());
            }
            for p in parents {
                let slug = graph
                    .reviews
                    .iter()
                    .filter_map(|r| r.specialist.as_ref())
                    .find_map(|plan| specialist::connection_slug(plan, &id));
                graph.action(key.clone(), slug, "reconnect", p)
            }
            continue;
        }
        let r = Box::pin(inspect(
            db,
            tx,
            Some(&state.encryption_keys),
            ResourceKind::Connection,
            &id,
            dest,
            None,
            &Default::default(),
            leases,
        ))
        .await?;
        let mut blockers = r.blockers.clone();
        // A refresh must not silently remove a previously selected grant
        // (or add a previously omitted one) while rechecking the revision.
        let manifest = r.connection.as_ref().ok_or_else(stale)?;
        let selected = if data.takeover.is_some() {
            // The unit classifies only dedicated app credentials. A busy
            // classified credential remains selected and blocks publication.
            !data.exclude.contains(&key) && manifest.credential_class.is_some()
        } else if manifest.refreshing && !row.preview_version.is_empty() {
            data.items.iter().any(|i| i.slot == key)
        } else {
            !data.exclude.contains(&key) && (explicit || blockers.is_empty())
        };
        if !connection_enabled {
            blockers.push(DISABLED.into())
        }
        dependencies.push((key.clone(), r.version.clone(), selected));
        if !selected {
            if data.takeover.is_some()
                && explicit
                && parents.is_empty()
                && !data.exclude.contains(&key)
            {
                graph.actions.push(HandoverAction {
                    slot: key.clone(),
                    slug: Some(r.name.clone()),
                    action: "reconnect".into(),
                    affected: vec![],
                });
            }
            for p in &parents {
                graph.action(key.clone(), Some(r.name.clone()), "reconnect", p.clone())
            }
        } else {
            moved.insert(id);
        }
        graph.push(&r, selected, parents, blockers, None, r.name.clone())?;
        if selected {
            graph.reviews.push(r);
        }
    }
    let automation_enabled = enabled(automation::gate(db, actor).await)?;
    for id in automations {
        let key = slot("automation", &id);
        let raw = db
            .collection::<Document>(TRIGGERS)
            .find_one(doc! {"_id":&id,"user_id":owner,"delivery.type":"assistant"})
            .projection(doc! {"delivery.agent_id":1,"user_service_id":1,"label":1})
            .session(&mut *tx)
            .await?
            .ok_or_else(stale)?;
        let target = raw
            .get_document("delivery")
            .and_then(|d| d.get_str("agent_id"))
            .map_err(|_| stale())?;
        let parents: Vec<_> = data
            .specialists
            .contains_key(target)
            .then(|| slot("specialist", target))
            .into_iter()
            .collect();
        let selected = !data.exclude.contains(&key);
        if selected && graph.display.iter().filter(|item| item.selected).count() >= CAP {
            return Err(oversized());
        }
        let mut r = match Box::pin(inspect(
            db,
            tx,
            None,
            ResourceKind::Automation,
            &id,
            dest,
            None,
            &Default::default(),
            leases,
        ))
        .await
        {
            Err(AppError::Conflict(reason)) => {
                if selected && !row.preview_version.is_empty() {
                    return Err(AppError::Conflict(reason));
                }
                graph.display.push(Item {
                    slot: key,
                    kind: "automation".into(),
                    name: raw.get_str("label").unwrap_or_default().into(),
                    selected,
                    parents,
                    blockers: vec![reason],
                    specialist: None,
                    automation: None,
                });
                continue;
            }
            other => other?,
        };
        let mut blockers = r.blockers.clone();
        if !automation_enabled {
            blockers.push(DISABLED.into())
        }
        if selected && let Some(a) = &mut r.automation {
            a.choose_agent = Some(!a.nyxbot && parents.is_empty());
            if a.choose_agent == Some(true) {
                graph.action(key.clone(), None, "choose_agent", key.clone())
            }
            if a.webhook {
                graph.action(key.clone(), None, "rotate_webhook", key.clone())
            }
            if let Ok(service) = raw.get_str("user_service_id") {
                a.reconnect = Some(!moved.contains(service));
                if !moved.contains(service) {
                    graph.action(
                        slot("connection", service),
                        a.connection_slug.clone(),
                        "reconnect",
                        key.clone(),
                    )
                }
            }
        }
        graph.push(&r, selected, parents, blockers, None, r.name.clone())?;
        if selected {
            graph.reviews.push(r);
        }
    }
    for action in graph.actions.iter().filter(|a| a.action == "reconnect") {
        let (Some(id), Some(slug)) = (
            action.slot.strip_prefix("connection:"),
            action.slug.as_ref(),
        ) else {
            continue;
        };
        let Some(mut snapshot) = reconnect::snapshot(db, tx, id, slug).await? else {
            continue;
        };
        snapshot.slot = opaque_connection(&row.resource_id, id);
        for parent in &action.affected {
            if let Some(agent) = parent.strip_prefix("specialist:") {
                let source = &graph
                    .reviews
                    .iter()
                    .find(|r| r.kind == ResourceKind::Specialist && r.resource_id == agent)
                    .and_then(|r| r.specialist.as_ref())
                    .ok_or_else(stale)?
                    .source;
                snapshot.grants.push(ReconnectGrant {
                    specialist: parent.clone(),
                    operations: source.operation_scopes.get(id).cloned(),
                    guest_operations: source.guest_operation_scopes.get(id).cloned(),
                    guest_level: source.guest_access.get(id).copied().unwrap_or_default(),
                });
            } else if parent.starts_with("automation:") {
                snapshot.automations.push(parent.clone());
            }
        }
        graph.reconnect.push(snapshot);
    }
    if data.takeover.is_some() {
        for action in &graph.actions {
            let kind = match action.action.as_str() {
                "reconnect" => "connection_setup",
                "connect_bot" => "channel_bot_setup",
                _ => continue,
            };
            graph.items.push(HandoverItem {
                kind: kind.into(),
                slot: action.slot.clone(),
                source_id: action.slot.split_once(':').ok_or_else(stale)?.1.into(),
                version: String::new(),
                include_memory: None,
                destination_id: None,
            });
        }
        if graph.items.len() > CAP {
            return Err(oversized());
        }
        if graph.items.is_empty() {
            graph
                .blockers
                .push("Select an eligible item for the handover.".into());
        }
    }
    let canonical = serde_json::to_vec(&(
        owner,
        dest,
        &data.specialists,
        &data.connections,
        &data.automations,
        &data.exclude,
        &graph.items,
        &dependencies,
        &graph.actions,
        &graph.reconnect,
    ))
    .map_err(|_| stale())?;
    let mut digest = Sha256::new();
    if let Some(d) = &data.takeover {
        digest.update(
            serde_json::to_vec(&(
                actor,
                &d.org_id,
                &d.membership_id,
                &data.channel_bots,
                d.revoked_at.timestamp_millis(),
                d.eligibility_revision,
            ))
            .map_err(|_| stale())?,
        );
    }
    digest.update(canonical);
    graph.version = hex::encode(digest.finalize());
    Ok(graph)
}

pub(super) async fn session_fence(
    db: &Database,
    tx: &mut ClientSession,
    person: &str,
    session: &str,
) -> AppResult<()> {
    if db.collection::<Document>(crate::models::session::COLLECTION_NAME)
        .update_one(doc!{"_id":session,"user_id":person,"revoked":false,"expires_at":{"$gt":bson::DateTime::now()}},
        doc!{"$inc":{"ownership_transfer_revision":1_i64}}).session(tx).await?.matched_count!=1 {
        return Err(AppError::Forbidden("A live first-party session is required.".into()))
    }
    Ok(())
}

pub(crate) async fn preview(
    state: &AppState,
    owner: &str,
    session: &str,
    input: Selection,
) -> AppResult<Manifest> {
    Box::pin(preview_for(state, owner, session, input, None)).await
}

pub(crate) async fn preview_for(
    state: &AppState,
    owner: &str,
    session: &str,
    input: Selection,
    initiator: Option<&takeover::Initiator>,
) -> AppResult<Manifest> {
    valid_id(&input.new_owner_user_id)?;
    if (initiator.is_none() && (!input.channel_bots.is_empty() || input.specialists.is_empty()))
        || input.new_owner_user_id == initiator.map_or(owner, |admin| admin.source.as_str())
    {
        return Err(AppError::ValidationError(
            "Choose a specialist and a different destination.".into(),
        ));
    }
    if input.specialists.len()
        + input.connections.len()
        + input.automations.len()
        + input.channel_bots.len()
        > CAP
        || input.exclude.len() > 512
    {
        return Err(oversized());
    }
    for id in input
        .specialists
        .keys()
        .chain(&input.connections)
        .chain(&input.channel_bots)
        .chain(&input.automations)
    {
        valid_id(id)?;
    }
    for value in &input.exclude {
        let Some(("connection" | "automation" | "channel_bot", id)) = value.split_once(':') else {
            return Err(stale());
        };
        valid_id(id)?;
    }
    let takeover = match initiator {
        Some(i) if i.admin == owner && i.session == session => Some(i.departure(&state.db).await?),
        Some(_) => return Err(stale()),
        None => None,
    };
    let id = Uuid::new_v4().to_string();
    let mut row = PendingTransfer {
        request_id: id.clone(),
        invitation_id: Uuid::new_v4().to_string(),
        resource_kind: "handover".into(),
        resource_id: id.clone(),
        resource_name: "Handover".into(),
        actor_user_id: owner.into(),
        previous_owner_user_id: initiator.map_or(owner, |i| &i.source).into(),
        new_owner_user_id: input.new_owner_user_id,
        first_party_human: true,
        actor_session_id: Some(session.into()),
        actor_key_name: None,
        actor_ip_address: None,
        actor_user_agent: None,
        actor_api_key_id: None,
        platform_authority: false,
        tool_transfer: Some(false),
        closed: None,
        accepted_at: None,
        preview_version: String::new(),
        routes_to_retire: 0,
        include_memory: None,
        expires_at: Utc::now() + chrono::Duration::minutes(30),
        handover: Some(Handover {
            takeover: takeover.map(Box::new),
            draft: true,
            counts: Default::default(),
            has_required_actions: false,
            specialists: input.specialists,
            connections: input.connections.into_iter().collect(),
            channel_bots: input.channel_bots.into_iter().collect(),
            automations: input.automations.into_iter().collect(),
            exclude: input.exclude.into_iter().collect(),
            items: vec![],
        }),
    };
    let db = &state.db;
    let mut tx = db.client().start_session().await?;
    tx.start_transaction().await?;
    let graph = Box::pin(inspect_graph(state, &mut tx, &row, &[])).await?;
    tx.abort_transaction().await?;
    if !graph.blocked() {
        row.preview_version = graph.version.clone();
        row.routes_to_retire = graph.routes_to_retire();
        row.handover.as_mut().ok_or_else(stale)?.items = graph.items.clone();
        db.collection::<PendingTransfer>(PENDING)
            .insert_one(row)
            .await?;
    }
    Ok(graph.manifest(id, false))
}

pub(crate) async fn offer(
    state: &AppState,
    owner: &str,
    session: &str,
    request: &Offer,
) -> AppResult<String> {
    Box::pin(offer_for(state, owner, session, request, None)).await
}
pub(crate) async fn offer_for(
    state: &AppState,
    owner: &str,
    session: &str,
    request: &Offer,
    initiator: Option<&takeover::Initiator>,
) -> AppResult<String> {
    if !Uuid::parse_str(&request.request_id).is_ok_and(|id| id.get_version_num() == 4) {
        return Err(AppError::ValidationError(
            "A request UUID is required.".into(),
        ));
    }
    let proposal = Proposal {
        state,
        actor: owner,
        session,
        request,
        initiator,
    };
    transaction::run_send(&state.db, &proposal, |tx, proposal| {
        Box::pin(async move { transaction_result(proposal.apply(tx).await) })
    })
    .await
    .map_err(map_transaction_error)
}

struct Proposal<'a> {
    state: &'a AppState,
    actor: &'a str,
    session: &'a str,
    request: &'a Offer,
    initiator: Option<&'a takeover::Initiator>,
}

impl Proposal<'_> {
    fn matches(&self, row: &PendingTransfer) -> bool {
        row.actor_user_id == self.actor
            && row.resource_id == self.request.preview_id
            && row.preview_version == self.request.expected_version
            && match self.initiator {
                Some(i) => i.matches(row),
                None => {
                    takeover::departure(row).is_none() && row.previous_owner_user_id == self.actor
                }
            }
    }

    async fn apply(&self, tx: &mut ClientSession) -> AppResult<String> {
        let db = &self.state.db;
        let request = self.request;
        let rows = db.collection::<PendingTransfer>(PENDING);
        session_fence(db, tx, self.actor, self.session).await?;
        if let Some(old) = rows
            .find_one(doc! {"_id":&request.request_id})
            .session(&mut *tx)
            .await?
        {
            if !self.matches(&old)
                || old.handover.as_ref().is_none_or(|h| h.draft)
                || old.closed.is_some()
                || old.expires_at <= Utc::now()
            {
                return Err(stale());
            }
            if self.initiator.is_some() {
                takeover::fence(db, tx, &old).await?;
            }
            return Ok(old.invitation_id);
        }
        let mut row=rows.find_one_and_delete(doc!{
            "_id":&request.preview_id,"preview_version":&request.expected_version,
            "actor_user_id":self.actor,"handover.draft":true,"expires_at":{"$gt":bson::DateTime::now()}
        }).session(&mut *tx).await?.ok_or_else(stale)?;
        if !self.matches(&row) {
            return Err(stale());
        }
        row.actor_session_id = Some(self.session.into());
        let graph = Box::pin(inspect_graph(self.state, tx, &row, &[])).await?;
        graph.check(&row)?;
        takeover::check_overlap(db, tx, &row).await?;
        let data = row.handover.as_mut().ok_or_else(stale)?;
        data.draft = false;
        for item in &data.items {
            if !matches!(item.kind.as_str(), "connection_setup" | "channel_bot_setup") {
                *data.counts.entry(item.kind.clone()).or_default() += 1;
            }
        }
        data.has_required_actions = graph.requires_setup(db, tx, &row.new_owner_user_id).await?;
        row.request_id = request.request_id.clone();
        row.invitation_id = Uuid::new_v4().to_string();
        row.expires_at = Utc::now() + chrono::Duration::hours(24);
        rows.insert_one(&row).session(&mut *tx).await?;
        if self.initiator.is_some() {
            takeover::record(db, tx, &row, "offered").await?;
        } else {
            audit(db, tx, &row, self.actor, "handover_offered").await?;
        }
        Ok(row.invitation_id)
    }
}

pub(super) async fn audit(
    db: &Database,
    tx: &mut ClientSession,
    row: &PendingTransfer,
    actor: &str,
    event: &str,
) -> AppResult<()> {
    let mut counts = BTreeMap::new();
    for item in &row.handover.as_ref().ok_or_else(stale)?.items {
        *counts.entry(&item.kind).or_insert(0usize) += 1;
    }
    let mut intents = Vec::with_capacity(2);
    for owner in [&row.previous_owner_user_id, &row.new_owner_user_id] {
        let subject = AuditActor {
            user_id: owner.clone(),
            api_key_id: None,
            api_key_name: None,
            ip_address: None,
            user_agent: None,
        };
        let metadata = serde_json::json!({
            "actor_user_id":actor,"invitation_id":row.invitation_id,"revision":row.preview_version,"counts":counts,"outcome":event
        });
        if event == "handover_accepted" {
            intents.push(audit_service::required::intent_preserving_actor(
                &subject,
                event,
                Some(metadata),
            )?);
        } else {
            let chain = audit_service::audit_chain_hmac_key()
                .ok_or_else(|| AppError::Internal("Audit chain unavailable".into()))?;
            audit_service::log_actor_event_in_session(db, tx, chain, &subject, event, metadata)
                .await?;
        }
    }
    if !intents.is_empty() {
        crate::services::security_effect_service::enqueue_in_session(db, tx, &intents).await?;
    }
    Ok(())
}

fn selected(data: &Handover, id: &str) -> bool {
    data.items
        .iter()
        .any(|i| i.kind == "channel_bot" && i.source_id == id)
}

async fn prepare(
    state: &AppState,
    row: &PendingTransfer,
    recipient: Option<&str>,
    options: &specialist::Options,
) -> AppResult<Graph> {
    let data = row
        .handover
        .as_ref()
        .filter(|h| !h.draft)
        .ok_or_else(stale)?;
    let mut session = state.db.client().start_session().await?;
    session.start_transaction().await?;
    let mut graph = Box::pin(inspect_graph(state, &mut session, row, &[])).await?;
    session.abort_transaction().await?;
    if graph.version != row.preview_version {
        return Err(stale());
    }
    if let Some(person) = recipient {
        let demand = specialist::Demand {
            specialists: data.specialists.len() as u64,
            bots: data
                .items
                .iter()
                .filter(|i| i.kind == "channel_bot")
                .count() as u64,
        };
        graph.blockers = specialist::capacity_blockers(
            &state.db,
            &mut session,
            &row.new_owner_user_id,
            state.config.channel_relay_max_bots_per_user,
            demand,
        )
        .await?;
        for r in &mut graph.reviews {
            if let Some(plan) = &mut r.specialist {
                plan.bots.retain(|b| selected(data, &b.id));
                Box::pin(specialist::prepare_recipient(
                    &state.db, r, person, options, None,
                ))
                .await?;
                let item = graph
                    .display
                    .iter_mut()
                    .find(|i| i.slot == slot("specialist", &r.resource_id))
                    .ok_or_else(stale)?;
                item.blockers.clone_from(&r.blockers);
                item.specialist.clone_from(&r.specialist);
            }
        }
    }
    Ok(graph)
}

pub(crate) async fn review(
    state: &AppState,
    row: &PendingTransfer,
    recipient: Option<&str>,
    options: &specialist::Options,
) -> AppResult<Manifest> {
    let graph = Box::pin(prepare(state, row, recipient, options)).await?;
    Ok(graph.manifest(row.resource_id.clone(), recipient.is_some()))
}

pub(crate) async fn detail(
    state: &AppState,
    person: &str,
    session: &str,
    direction: &str,
    invitation: &str,
    options: &specialist::Options,
) -> AppResult<Manifest> {
    let db = &state.db;
    let hidden = || AppError::NotFound("Pending transfer is unavailable".into());
    let (row, recipient) =
        match direction {
            "incoming" => (
                consent::for_recipient(db, invitation, person).await?,
                Some(person),
            ),
            "outgoing" => {
                let row=db.collection::<PendingTransfer>(PENDING).find_one(doc!{
                "invitation_id":invitation,"resource_kind":"handover","handover.draft":false,
                "actor_user_id":person,
                "expires_at":{"$gt":bson::DateTime::now()},"closed":null,"accepted_at":null
            }).await?.ok_or_else(hidden)?;
                if let Some(d) = takeover::departure(&row) {
                    takeover::authorize_admin(db, &d.org_id, person, session).await?;
                } else if row.previous_owner_user_id != person {
                    return Err(hidden());
                }
                (row, None)
            }
            _ => return Err(hidden()),
        };
    if row.resource_kind != "handover" || row.accepted_at.is_some() {
        return Err(hidden());
    }
    Box::pin(review(state, &row, recipient, options)).await
}

pub(crate) async fn receipts(db: &Database, person: &str) -> AppResult<Vec<Receipt>> {
    let owners = consent::admin_owners(db, person, false).await?;
    let rows:Vec<_>=db.collection::<OwnershipTransfer>(TRANSFERS)
        .find(doc!{"resource_kind":"handover","accepted_by":person,"new_owner_user_id":{"$in":owners}})
        .sort(doc!{"created_at":-1}).limit(50).await?.try_collect().await?;
    live_receipts(db, person, &rows).await
}

pub(crate) async fn live_receipt(
    db: &Database,
    person: &str,
    row: &OwnershipTransfer,
) -> AppResult<Option<Receipt>> {
    Ok(live_receipts(db, person, std::slice::from_ref(row))
        .await?
        .pop())
}

async fn by_id(
    db: &Database,
    collection: &str,
    ids: Vec<&str>,
    projection: Document,
) -> AppResult<HashMap<String, Document>> {
    let mut found = HashMap::new();
    if !ids.is_empty() {
        let mut cursor = db
            .collection::<Document>(collection)
            .find(doc! {"_id":{"$in":ids}})
            .projection(projection)
            .await?;
        while let Some(row) = cursor.try_next().await? {
            found.insert(row.get_str("_id").map_err(|_| stale())?.to_owned(), row);
        }
    }
    Ok(found)
}

async fn live_receipts(
    db: &Database,
    person: &str,
    rows: &[OwnershipTransfer],
) -> AppResult<Vec<Receipt>> {
    if rows.is_empty() || reconnect::gate(db, person).await.is_err() {
        return Ok(rows.iter().filter_map(receipt).collect());
    }
    let data: Vec<_> = rows.iter().filter_map(|r| r.handover.as_ref()).collect();
    let item_ids = |kind: &str| {
        data.iter()
            .flat_map(|d| &d.items)
            .filter(|i| i.kind == kind)
            .filter_map(|i| i.destination_id.as_deref())
            .collect::<Vec<_>>()
    };
    let installed = data
        .iter()
        .flat_map(|d| &d.reconnect)
        .filter_map(|s| s.installed.as_deref())
        .collect();
    let connections = by_id(
        db,
        USER_SERVICES,
        installed,
        doc! {"user_id":1,"is_active":1,"deleted_at":1},
    )
    .await?;
    let bots=by_id(db,BOTS,item_ids("channel_bot"),doc!{"user_id":1,"is_active":1,"last_verification.status":1,"last_verification.completed_at":1}).await?;
    let triggers = by_id(
        db,
        TRIGGERS,
        item_ids("automation"),
        doc! {"user_id":1,"delivery.agent_id":1,"schedule_state.transfer_setup.rotate_webhook":1},
    )
    .await?;
    let mut result = Vec::new();
    for row in rows {
        let (Some(mut view), Some(data)) = (receipt(row), row.handover.as_ref()) else {
            continue;
        };
        let owned =
            |doc: &&Document| doc.get_str("user_id").ok() == Some(row.new_owner_user_id.as_str());
        for action in &mut view.checklist {
            if action.action == "connect_bot" {
                action.href = Some("/channel-bots".into());
                action.resolved = Some(false);
                continue;
            }
            if action.action == "reconnect" {
                action.resolved = data
                    .reconnect
                    .iter()
                    .find(|s| s.slot == action.slot)
                    .map(|s| {
                        s.installed
                            .as_ref()
                            .and_then(|id| connections.get(id))
                            .filter(owned)
                            .is_some_and(|d| {
                                d.get_bool("is_active").unwrap_or(false)
                                    && d.get_datetime("deleted_at").is_err()
                            })
                    });
                continue;
            }
            let Some(id) = data
                .items
                .iter()
                .find(|i| i.slot == action.slot)
                .and_then(|i| i.destination_id.as_deref())
            else {
                continue;
            };
            action.resolved = Some(match action.action.as_str() {
                "verify_bot" => {
                    action.href = Some(format!("/channel-bots/{id}"));
                    bots.get(id)
                        .filter(owned)
                        .filter(|d| d.get_bool("is_active").unwrap_or(false))
                        .and_then(|d| d.get_document("last_verification").ok())
                        .is_some_and(|v| {
                            v.get_str("status").ok() == Some("verified")
                                && v.get_datetime("completed_at").is_ok_and(|at| {
                                    at.timestamp_millis() > row.created_at.timestamp_millis()
                                })
                        })
                }
                "choose_agent" | "rotate_webhook" => {
                    action.href = Some(
                        crate::services::assistant_links::AssistantPage::Automations {
                            setup: Some(id),
                            agent: None,
                        }
                        .path(),
                    );
                    triggers.get(id).filter(owned).is_some_and(|t| {
                        if action.action == "choose_agent" {
                            t.get_document("delivery")
                                .and_then(|d| d.get_str("agent_id"))
                                .is_ok_and(|id| !id.is_empty())
                        } else {
                            !t.get_document("schedule_state")
                                .and_then(|s| s.get_document("transfer_setup"))
                                .and_then(|s| s.get_bool("rotate_webhook"))
                                .unwrap_or(false)
                        }
                    })
                }
                _ => continue,
            });
        }
        result.push(view)
    }
    Ok(result)
}

pub(crate) async fn replay(
    db: &Database,
    invitation: &str,
    person: &str,
) -> AppResult<Option<OwnershipTransfer>> {
    let Some(row) = db
        .collection::<OwnershipTransfer>(TRANSFERS)
        .find_one(doc! {"invitation_id":invitation,"resource_kind":"handover"})
        .await?
    else {
        return Ok(None);
    };
    if row.new_owner_user_id != person
        && !crate::services::org_service::is_admin(db, person, &row.new_owner_user_id).await?
    {
        return Err(AppError::NotFound("Transfer unavailable".into()));
    }
    if row.accepted_by.as_deref() != Some(person) {
        return Err(consent::receipt_conflict(&row, Some(person)));
    }
    Ok(Some(row))
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static AUDIT_COMMITTED: std::sync::Arc<tokio::sync::Notify>;
    pub(crate) static PUBLISH_HOOK: crate::services::api_key_mutation_service::TransactionCollisionHook;
}

struct Acceptance<'a> {
    state: &'a AppState,
    row: &'a PendingTransfer,
    recipient: &'a AuditActor,
    session: &'a str,
    options: &'a specialist::Options,
    prepared: Graph,
    keys: HashMap<String, String>,
    leases: Vec<LeaseToken>,
}
impl Acceptance<'_> {
    async fn claim(&self, tx: &mut ClientSession) -> AppResult<Graph> {
        let db = &self.state.db;
        let row = self.row;
        let dest = &row.new_owner_user_id;
        let person = &self.recipient.user_id;
        session_fence(db, tx, person, self.session).await?;
        for owner in BTreeSet::from([&row.actor_user_id, dest, person]) {
            erasure_admission::fence_in_session(db, owner, tx).await?;
        }
        consent::claim(
            db,
            tx,
            &row.request_id,
            &row.invitation_id,
            person,
            dest,
            false,
        )
        .await?;
        access::authorize(
            db,
            tx,
            &row.actor_user_id,
            None,
            &row.actor_user_id,
            true,
            access::OwnershipPlatformAccess::Absent,
        )
        .await?;
        if db
            .collection::<Document>(USERS)
            .update_one(
                doc! {"_id":dest,"is_active":true},
                doc! {"$inc":{"ownership_transfer_revision":1_i64}},
            )
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        {
            return Err(stale());
        }
        let graph = Box::pin(inspect_graph(self.state, tx, row, &self.leases)).await?;
        graph.check(row)?;
        let data = row.handover.as_ref().ok_or_else(stale)?;
        for bot in graph
            .reviews
            .iter()
            .filter(|r| r.kind == ResourceKind::ChannelBot)
        {
            specialist::require_leases(bot, &self.leases)?;
        }
        if !data.channel_bots.is_empty() {
            let demand = specialist::Demand {
                specialists: data.specialists.len() as u64,
                bots: graph
                    .items
                    .iter()
                    .filter(|i| i.kind == "channel_bot")
                    .count() as u64,
            };
            let blockers = specialist::capacity_blockers(
                db,
                tx,
                dest,
                self.state.config.channel_relay_max_bots_per_user,
                demand,
            )
            .await?;
            if !blockers.is_empty() {
                return Err(AppError::Conflict(blockers.join(". ")));
            }
        }
        for plan in graph.reviews.iter().filter_map(|r| r.specialist.as_ref()) {
            for bot in plan.bots.iter().filter(|b| selected(data, &b.id)) {
                specialist::require_leases(&bot.asset, &self.leases)?;
            }
        }
        Ok(graph)
    }

    async fn publish(&self, tx: &mut Transaction) -> AppResult<OwnershipTransfer> {
        let db = &self.state.db;
        let row = self.row;
        let graph = Box::pin(self.claim(tx)).await?;
        #[cfg(test)]
        if let Ok(hook) = PUBLISH_HOOK.try_with(Clone::clone) {
            hook.begin_attempt();
            hook.after_reads().await;
            if hook.attempts() == 1 {
                // The independent writer finishes before publication reaches the outbox.
                AUDIT_COMMITTED.with(Clone::clone).notified().await;
            }
        }
        let keys: Option<&crate::crypto::aes::EncryptionKeys> = Some(&self.state.encryption_keys);
        let mut map = Mappings {
            invitation: Some(row.invitation_id.clone()),
            ..Default::default()
        };
        let dest = &row.new_owner_user_id;
        let person = &self.recipient.user_id;
        let decision = TransferDecision::Accept {
            invitation_id: row.invitation_id.clone(),
            recipient: self.recipient.clone(),
            recipient_session: Some(self.session.into()),
            enforce_admin_mfa: false,
        };
        let checklist = graph.recipient_actions(&row.resource_id, &self.prepared);
        let retired_routes = graph.routes_to_retire();
        let mut items = graph.items;
        let now = bson::DateTime::from_millis(
            graph
                .reviews
                .iter()
                .map(|r| r.updated_at.timestamp_millis().saturating_add(1))
                .max()
                .unwrap_or_default()
                .max(bson::DateTime::now().timestamp_millis()),
        );
        // All consent material is read before the first write to the graph.
        for kind in [
            ResourceKind::Connection,
            ResourceKind::Specialist,
            ResourceKind::ChannelBot,
            ResourceKind::Automation,
        ] {
            for r in graph.reviews.iter().filter(|r| r.kind == kind) {
                let old = &r.resource_id;
                let new = match kind {
                    ResourceKind::Connection => {
                        let key = self.keys.get(old).ok_or_else(stale)?;
                        let id =
                            Box::pin(connection::stage(db, tx, keys, r, Some(key), now)).await?;
                        map.connections.insert(old.clone(), id.clone());
                        id
                    }
                    ResourceKind::ChannelBot => {
                        Box::pin(super::move_asset(db, tx, r, keys, None, now)).await?;
                        if let Some(link) = graph.standalone_links.get(old) {
                            Box::pin(crate::services::nyxbot_channel_connection_service::retire_transfer_assignment(self.state,tx,link)).await?;
                        }
                        old.clone()
                    }
                    ResourceKind::Specialist => {
                        let mut plan = self
                            .prepared
                            .reviews
                            .iter()
                            .find(|p| p.kind == kind && p.resource_id == *old)
                            .and_then(|p| p.specialist.clone())
                            .ok_or_else(stale)?;
                        let mut options = self.options.clone();
                        options.mappings = specialist::map_moved_grants(
                            db,
                            tx,
                            &mut plan,
                            person,
                            dest,
                            &map.connections,
                        )
                        .await?;
                        let current = r.specialist.as_ref().ok_or_else(stale)?;
                        let id = Box::pin(specialist::stage(
                            db,
                            tx,
                            &plan,
                            current,
                            &options,
                            &decision,
                            dest,
                            keys,
                            now,
                            self.state.config.channel_relay_max_bots_per_user,
                        ))
                        .await?;
                        map.specialists.insert(old.clone(), id.clone());
                        id
                    }
                    ResourceKind::Automation => {
                        Box::pin(automation::stage(db, tx, keys, r, now, Some(&map))).await?
                    }
                    _ => return Err(stale()),
                };
                items
                    .iter_mut()
                    .find(|i| i.kind == kind.name() && i.source_id == *old)
                    .ok_or_else(stale)?
                    .destination_id = Some(new);
            }
        }
        // Moving specialists have already been remapped and retired. Only
        // live specialists left behind can still hold the old IDs.
        if !map.connections.is_empty() {
            let retired: Vec<_> = map.connections.keys().cloned().collect();
            Box::pin(
                crate::services::assistant_team_service::remove_deleted_connections(
                    db, tx, &retired, None,
                ),
            )
            .await?;
        }
        for i in &mut items {
            if i.kind == "connection_setup" {
                i.slot = opaque_connection(&row.resource_id, &i.source_id);
            }
            if i.kind == "channel_bot_setup" {
                i.slot = opaque_bot(&row.resource_id, &i.source_id);
            }
            if i.kind == "channel_bot" {
                i.destination_id = Some(i.source_id.clone())
            }
        }
        let mut reconnect = graph.reconnect;
        reconnect.retain_mut(|s| {
            let Some(action) = checklist.iter().find(|a| a.slot == s.slot) else {
                return false;
            };
            s.grants.retain(|g| action.affected.contains(&g.specialist));
            true
        });
        let receipt = OwnershipTransfer {
            handover: Some(HandoverReceipt {
                items,
                checklist,
                reconnect,
            }),
            accepted_by: Some(person.clone()),
            invitation_id: Some(row.invitation_id.clone()),
            id: row.request_id.clone(),
            actor_user_id: row.actor_user_id.clone(),
            actor_api_key_id: None,
            tool_transfer: false,
            resource_kind: row.resource_kind.clone(),
            resource_id: row.resource_id.clone(),
            previous_owner_user_id: row.previous_owner_user_id.clone(),
            new_owner_user_id: dest.clone(),
            preview_version: row.preview_version.clone(),
            retired_routes,
            created_at: Utc::now(),
            include_memory: None,
            destination_agent_id: None,
            mapping_digest: None,
            destination_automation_id: None,
            reconfigure_webhook: None,
            reset_policies: vec![],
        };
        db.collection::<OwnershipTransfer>(TRANSFERS)
            .insert_one(&receipt)
            .session(&mut **tx)
            .await?;
        if takeover::departure(row).is_some() {
            takeover::record(db, tx, row, "accepted").await?;
        } else {
            audit(db, tx, row, person, "handover_accepted").await?;
        }
        Ok(receipt)
    }
    async fn execute(&self) -> AppResult<OwnershipTransfer> {
        let db = &self.state.db;
        let mut check = db.client().start_session().await?;
        check.start_transaction().await?;
        Box::pin(self.claim(&mut check)).await?;
        check.abort_transaction().await?;
        let cancel = self.options.cancel.ok_or_else(stale)?;
        for r in &self.prepared.reviews {
            if r.kind == ResourceKind::Specialist {
                cancel(self.state, &self.row.previous_owner_user_id, &r.resource_id).await;
            }
        }
        transaction::run_send(db, self, |tx, ctx| {
            Box::pin(async move { transaction_result(Box::pin(ctx.publish(tx)).await) })
        })
        .await
        .map_err(map_transaction_error)
    }
}

pub(crate) async fn accept(
    state: &AppState,
    row: &PendingTransfer,
    recipient: &AuditActor,
    session: &str,
    options: &specialist::Options,
) -> AppResult<OwnershipTransfer> {
    let db = &state.db;
    let prepared = Box::pin(prepare(state, row, Some(&recipient.user_id), options)).await?;
    prepared.check(row)?;
    let mut names = BTreeSet::new();
    let mut keys = HashMap::new();
    for r in &prepared.reviews {
        if let Some(plan) = &r.specialist {
            names.insert(format!("ownership:specialist:{}", r.resource_id));
            for b in &plan.bots {
                if let Some(key) = &b.asset.oauth_credential_id {
                    names.insert(
                        crate::services::user_token_service::user_api_key_refresh_lease_name(key),
                    );
                }
            }
        } else if let Some(key) = &r.oauth_credential_id {
            names.insert(crate::services::user_token_service::user_api_key_refresh_lease_name(key));
        } else if r.kind == ResourceKind::Connection {
            let key = connection::refresh_key(db, &r.resource_id, &row.previous_owner_user_id)
                .await?
                .ok_or_else(stale)?;
            names
                .insert(crate::services::user_token_service::user_api_key_refresh_lease_name(&key));
            keys.insert(r.resource_id.clone(), key);
        }
    }
    let mut ctx = Acceptance {
        state,
        row,
        recipient,
        session,
        options,
        prepared,
        keys,
        leases: vec![],
    };
    let result = async {
        for name in names {
            ctx.leases.push(
                cluster_lease_runtime()
                    .acquire(db, &name)
                    .await?
                    .ok_or_else(busy)?,
            );
        }
        let work = Box::pin(ctx.execute());
        specialist::renew(db, &ctx.leases, work)
            .await
            .ok_or_else(busy)?
    }
    .await;
    for lease in &ctx.leases {
        let _ = LeaseStore::release(db, lease).await;
    }
    result
}
