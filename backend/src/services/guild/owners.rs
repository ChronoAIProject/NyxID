//! Display-only attribution. Never use an owner label to authorize a call.
use super::directory::Directory;
use crate::{
    AppState,
    models::{
        assistant_acknowledgement::AssistantAcknowledgement as Card,
        assistant_message::{AssistantMessage, WorkspaceAgentLabel as Label},
        nyxbot_channel::NoticeLanguage,
    },
    services::{
        assistant_team_service,
        organization_directory::{self, Audience},
    },
};
use guild_client::contract::{ids::WorkspaceId, org::Owner, runtime::AgentOwner};
use mongodb::{Database, bson::doc};
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::OnceCell,
    time::{Instant, timeout_at},
};

pub(super) fn plain(raw: &str) -> Option<String> {
    let name: String = raw.chars().filter(|c| {
        !c.is_control() && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }).take(80).collect();
    let name = name.trim();
    (!name.is_empty() && !assistant_team_service::looks_secret(name)).then(|| name.to_owned())
}

#[derive(Default)]
pub(super) struct Names {
    members: HashMap<String, String>,
    organization: Option<String>,
    failed: bool,
}

impl Names {
    pub fn unavailable() -> Self {
        Self {
            failed: true,
            ..Self::default()
        }
    }

    pub fn add(&mut self, id: &str, raw: &str) {
        if self.members.len() < 600
            && let Some(value) = plain(raw)
        {
            self.members.insert(id.to_owned(), value);
        }
    }

    pub async fn organization(&mut self, db: &Database, viewer: &str, owner: &Owner) -> bool {
        let Owner::Organization(id) = owner else {
            return true;
        };
        let Ok(rows) = organization_directory::lookup(
            db,
            doc! {"member_user_id":viewer,"org_user_id":id},
            Audience::Userinfo { names: true },
        )
        .await
        else {
            return false;
        };
        self.organization = rows
            .into_iter()
            .find(|r| r.org_user_id == *id)
            .and_then(|r| plain(r.name.as_deref()?));
        true
    }

    pub async fn own_organization(&mut self, db: &Database, org: &str) {
        // Only after the workspace owner and the organization share agree.
        self.organization = db
            .collection::<mongodb::bson::Document>(crate::models::user::COLLECTION_NAME)
            .find_one(doc! {"_id":org,"is_active":true,"user_type":"org"})
            .projection(doc! {"display_name":1})
            .await
            .ok()
            .flatten()
            .and_then(|r| plain(r.get_str("display_name").ok()?));
    }

    pub fn member(&self, id: &str) -> Option<&str> {
        self.members.get(id).map(String::as_str)
    }

    pub fn attach(&self, row: &mut serde_json::Value, viewer: &AgentOwner, owner: &AgentOwner) {
        if self.failed {
            return;
        }
        let label = match owner {
            AgentOwner::Member(_) if viewer == owner => "you",
            AgentOwner::Member(id) => {
                let Some(name) = self.members.get(id.as_str()) else {
                    return;
                };
                name
            }
            AgentOwner::Workspace => self.organization.as_deref().unwrap_or("the workspace"),
        };
        row["belongs_to"] = serde_json::json!(label);
    }

    fn qualify(&self, text: &mut String, label: &Label, language: &str) {
        if self.failed {
            return;
        }
        // A zero-length label anchors a member speaker. Older replicas
        // ignore empty ranges and keep the generic attribution.
        if label.start == 0
            && label.end == 0
            && let Some((role, prefix)) = [
                (MEMBER_SPEAKER, "Workspace member "),
                (member_role(NoticeLanguage::Simplified), "工作区成员"),
                (member_role(NoticeLanguage::Traditional), "工作區成員"),
            ]
            .into_iter()
            .find(|(role, _)| text.starts_with(*role))
            && let Some(name) = label.member.as_deref().and_then(|id| self.member(id))
        {
            let name = name.replace(['“', '”'], "\"");
            text.replace_range(..role.len(), &format!("{prefix}“{name}”"));
            return;
        }
        let chinese = language.starts_with("zh");
        let range = label.start as usize..label.end as usize;
        let Some(agent) = text.get(range.clone()).filter(|v| !v.is_empty()) else {
            return;
        };
        let name = match &label.member {
            Some(id) => {
                let Some(name) = self.members.get(id) else {
                    return;
                };
                name
            }
            None => self.organization.as_deref().unwrap_or(match language {
                "zh-TW" | "zh-Hant" | "zh-HK" => "工作區",
                _ if chinese => "工作区",
                _ => "the workspace",
            }),
        };
        let name = name.replace(['“', '”'], "\"");
        let display = if chinese {
            format!("{name} 的 {agent}")
        } else {
            format!("{agent} of {name}")
        };
        text.replace_range(range, &display);
    }
}

pub(super) async fn visible_organization(db: &Database, viewer: &str, org: &str) -> Option<String> {
    let mut names = Names::default();
    names
        .organization(db, viewer, &Owner::Organization(org.to_owned()))
        .await;
    names.organization
}

pub(super) const MEMBER_SPEAKER: &str = "A workspace member";

pub(super) fn member_role(language: NoticeLanguage) -> &'static str {
    match language {
        NoticeLanguage::English => MEMBER_SPEAKER,
        NoticeLanguage::Simplified => "一位工作区成员",
        NoticeLanguage::Traditional => "一位工作區成員",
    }
}

pub(super) fn member_speaker(workspace: &WorkspaceId, member: &str) -> Label {
    Label {
        workspace: workspace.to_string(),
        member: Some(member.to_owned()),
        start: 0,
        end: 0,
    }
}

pub(super) fn reference(
    workspace: &WorkspaceId,
    viewer: &AgentOwner,
    owner: &AgentOwner,
    prefix: &str,
    name: &str,
) -> Option<Label> {
    if viewer == owner || name.is_empty() {
        return None;
    }
    Some(Label {
        workspace: workspace.to_string(),
        member: match owner {
            AgentOwner::Member(m) => Some(m.to_string()),
            AgentOwner::Workspace => None,
        },
        start: prefix.len() as u32,
        end: (prefix.len() + name.len()) as u32,
    })
}

fn labels(row: &AssistantMessage) -> &[Label] {
    row.turn_metadata
        .as_ref()
        .map_or(&[], |m| m.workspace_labels.as_slice())
}

const CAPACITY: usize = 256;
const LIFETIME: Duration = Duration::from_secs(60);
const RETRY: Duration = Duration::from_secs(5);

struct Cached {
    expires: Instant,
    names: Option<Arc<Names>>,
}

struct Slot {
    viewer: String,
    workspace: String,
    value: Arc<OnceCell<Cached>>,
}

#[derive(Default)]
pub(super) struct HistoryCache(Mutex<VecDeque<Slot>>);

impl HistoryCache {
    // Never await under the queue lock. Keep ongoing lookups pinned, even
    // at capacity. A cancelled initializer leaves an empty cell we can reuse.
    fn slot(&self, viewer: &str, workspace: &str) -> Option<Arc<OnceCell<Cached>>> {
        let mut slots = self.0.lock().unwrap();
        let now = Instant::now();
        slots.retain(|s| s.value.get().is_none_or(|entry| entry.expires > now));
        if let Some(slot) = slots
            .iter()
            .find(|s| s.viewer == viewer && s.workspace == workspace)
        {
            return Some(slot.value.clone());
        }
        if slots.len() >= CAPACITY {
            let oldest = slots
                .iter()
                .position(|s| Arc::strong_count(&s.value) == 1)?;
            slots.remove(oldest);
        }
        let value = Arc::new(OnceCell::new());
        slots.push_back(Slot {
            viewer: viewer.into(),
            workspace: workspace.into(),
            value: value.clone(),
        });
        Some(value)
    }

    async fn resolve(
        &self,
        viewer: &str,
        workspace: &str,
        deadline: Instant,
        load: impl Future<Output = Option<Names>>,
    ) -> Option<(Instant, Arc<Names>)> {
        let slot = self.slot(viewer, workspace)?;
        let entry = slot
            .get_or_init(|| async {
                let started = Instant::now();
                // Bound the initializer itself so a timeout is cached, too.
                match timeout_at(deadline, load).await {
                    Ok(Some(names)) => Cached {
                        expires: started + LIFETIME,
                        names: Some(Arc::new(names)),
                    },
                    _ => Cached {
                        expires: Instant::now() + RETRY,
                        names: None,
                    },
                }
            })
            .await;
        Some((entry.expires, entry.names.clone()?))
    }
}

async fn viewer_names(
    state: &AppState,
    viewer: &str,
    id: &str,
    deadline: Instant,
    directory: &OnceCell<Option<Directory>>,
) -> Option<(Instant, Arc<Names>)> {
    state
        .guild
        .as_ref()?
        .history_labels
        .resolve(viewer, id, deadline, async {
            let workspace = WorkspaceId::try_from(id.to_owned()).ok()?;
            let directory = directory
                .get_or_init(|| async { Directory::connect(state).await.ok() })
                .await
                .as_ref()?;
            let mut b = directory
                .lookup(
                    workspace,
                    viewer,
                    crate::models::guild_share::OwnerKind::Person,
                    true,
                )
                .await
                .ok()??;
            if b.names.failed || !b.names.organization(&state.db, viewer, &b.info.owner).await {
                return None;
            }
            Some(b.names)
        })
        .await
}

pub(super) async fn workspace_names(
    state: &AppState,
    viewer: &str,
    id: &str,
) -> Option<Arc<Names>> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let (expires, names) = timeout_at(
        deadline,
        viewer_names(state, viewer, id, deadline, &OnceCell::new()),
    )
    .await
    .ok()??;
    (expires > Instant::now()).then_some(names)
}

// Render the already-authorized page only. No display names on the durable
// message, confirmed action, dispatch request or replay identity.
pub(crate) async fn present(
    state: &AppState,
    viewer: &str,
    rows: &mut [AssistantMessage],
    cards: &mut [Card],
    language: &str,
) {
    let workspaces: BTreeSet<_> = cards
        .iter()
        .filter_map(|c| c.confirmation.as_ref()?.workspace_label.as_deref())
        .chain(rows.iter().rev().flat_map(labels))
        .map(|l| l.workspace.clone())
        .collect();
    if state.guild.is_none() || workspaces.is_empty() {
        return;
    }
    let mut book = HashMap::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    // A warm page does not even open the runtime connection. Cold entries
    // on the same page share one connection and the same time budget.
    let directory = OnceCell::new();
    let _ = timeout_at(deadline, async {
        for id in workspaces.into_iter().take(8) {
            if Instant::now() >= deadline {
                break;
            }
            let names = viewer_names(state, viewer, &id, deadline, &directory).await;
            if let Some(names) = names {
                book.insert(id, names);
            }
        }
    })
    .await;
    // A cold workspace on this page may have delayed an earlier hit.
    let now = Instant::now();
    let current = |label: &Label| {
        book.get(&label.workspace)
            .filter(|(expires, _)| *expires > now)
            .map(|(_, names)| names)
    };
    for row in rows {
        if let Some(meta) = &row.turn_metadata {
            for label in meta.workspace_labels.iter().rev() {
                if let Some(names) = current(label) {
                    names.qualify(&mut row.text, label, language);
                }
            }
        }
    }
    for card in cards {
        if let Some(label) = card
            .confirmation
            .as_ref()
            .and_then(|c| c.workspace_label.as_deref())
            && let Some(names) = current(label)
        {
            names.qualify(&mut card.summary, label, language);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use tokio::time::advance;

    #[tokio::test(start_paused = true)]
    async fn concurrent_history_reads_share_one_lookup_until_expiry() {
        let cache = HistoryCache::default();
        let calls = Cell::new(0);
        let read = || {
            cache.resolve(
                "viewer",
                "workspace",
                Instant::now() + Duration::from_secs(2),
                async {
                    calls.set(calls.get() + 1);
                    tokio::task::yield_now().await;
                    Some(Names::default())
                },
            )
        };
        let (left, right) = tokio::join!(read(), read());
        let first = left.unwrap().1;
        assert!(Arc::ptr_eq(&first, &right.unwrap().1));
        advance(Duration::from_secs(59)).await;
        assert!(Arc::ptr_eq(&first, &read().await.unwrap().1));
        assert_eq!(calls.get(), 1);
        advance(Duration::from_secs(1)).await;
        assert!(!Arc::ptr_eq(&first, &read().await.unwrap().1));
        assert_eq!(calls.get(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn history_outage_and_timeout_back_off_for_five_seconds() {
        let cache = HistoryCache::default();
        let calls = Cell::new(0);
        let read = || {
            cache.resolve(
                "viewer",
                "workspace",
                Instant::now() + Duration::from_secs(2),
                async {
                    calls.set(calls.get() + 1);
                    match calls.get() {
                        1 => None,
                        2 => std::future::pending().await,
                        _ => Some(Names::default()),
                    }
                },
            )
        };
        for expected in [1, 2] {
            assert!(read().await.is_none());
            advance(Duration::from_secs(4)).await;
            assert!(read().await.is_none());
            assert_eq!(calls.get(), expected);
            advance(Duration::from_secs(1)).await;
        }
        assert!(read().await.is_some());
        assert_eq!(calls.get(), 3);
    }

    #[tokio::test]
    async fn history_names_are_private_to_the_viewer_and_workspace() {
        let cache = HistoryCache::default();
        for (viewer, workspace, name) in [("a", "one", "A"), ("b", "one", "B"), ("a", "two", "C")] {
            let (_, found) = cache
                .resolve(
                    viewer,
                    workspace,
                    Instant::now() + Duration::from_secs(2),
                    async {
                        let mut names = Names::default();
                        names.add("same-member-id", name);
                        Some(names)
                    },
                )
                .await
                .unwrap();
            assert_eq!(found.members["same-member-id"], name);
        }
    }

    #[test]
    fn history_cache_evicts_the_oldest_idle_slot_and_never_duplicates_a_load() {
        let cache = HistoryCache::default();
        let first = cache.slot("a", "one").unwrap();
        let second = Arc::downgrade(&cache.slot("b", "two").unwrap());
        for i in 2..CAPACITY {
            cache.slot("a", &i.to_string()).unwrap();
        }
        cache.slot("a", "extra").unwrap();
        assert!(second.upgrade().is_none());
        assert!(Arc::ptr_eq(&first, &cache.slot("a", "one").unwrap()));
        assert_eq!(cache.0.lock().unwrap().len(), CAPACITY);
    }
}
