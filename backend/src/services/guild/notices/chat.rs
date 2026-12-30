//! The only durable copy of the message is the owner's private transcript.
//! Keep a restartable reference to it until the bound post has been tried.
use super::*;
use crate::models::{
    assistant_agent,
    assistant_conversation::{self, AssistantConversation},
    assistant_message, assistant_settings, guild_link,
};
use serde::{Deserialize, Serialize};

const GATE: &str = "workspace_ask_chat";

#[derive(Serialize, Deserialize)]
pub(crate) struct Destination {
    pub chat: String,
    pub binding: String,
    pub language: NoticeLanguage,
}

#[async_trait::async_trait]
pub(crate) trait Transport: Send + Sync {
    async fn destination(
        &self,
        state: &AppState,
        user: &str,
        agent: &str,
    ) -> AppResult<Option<Destination>>;
    async fn send(&self, state: &AppState, post: Post<'_>) -> AppResult<()>;
}

pub(crate) struct Post<'a> {
    pub user: &'a str,
    pub agent: &'a str,
    pub destination: &'a Destination,
    pub text: &'a str,
    pub occurrence: &'a str,
}

#[derive(Deserialize)]
pub(super) struct Pending {
    #[serde(default)]
    attempts: u32,
    user_id: String,
    workspace: String,
    agent: String,
    home: String,
    occurrence: String,
    rows: Vec<String>,
    pending_at: DateTime,
    destination: Destination,
}

impl Audience<'_> {
    async fn coordinator(&self) -> AppResult<Option<String>> {
        let Some(id) = &self.ws.coordinator else {
            return Ok(None);
        };
        let Some(a) = agent(self.dir, &self.ws.id, id).await? else {
            return Ok(None);
        };
        if a.owner != AgentOwner::Member(self.member.clone())
            || a.state != AgentState::Active
            || !a.enabled
            || self
                .state
                .guild
                .as_ref()
                .is_none_or(|cfg| cfg.runtime_id != a.runtime_id.as_str())
            || !self.published(&a).await?
            || registration::agent(&self.state.db, self.user, &a.external_id)
                .await?
                .is_none()
        {
            return Ok(None);
        }
        Ok(Some(a.external_id))
    }
}

// A signed requester question already has a private delivery with reply
// instructions. Match that exact receipt, never the workspace or goal alone.
async fn linked(db: &Database, row: &Row, preview: &Preview) -> AppResult<bool> {
    let source = row.source.workspace_ask.as_ref().ok_or_else(unavailable)?;
    let (Some(root), Some(item)) = (&preview.root, &source.item) else {
        return Ok(false);
    };
    if preview.kind != "question" {
        return Ok(false);
    }
    let link = db
        .collection::<guild_link::Link>(guild_link::COLLECTION_NAME)
        .find_one(doc! {
            "runtime_id":&source.runtime,"workspace_id":&row.source.id,"user_id":&row.user_id,
            "member_id":&source.member,"item":root,"parent":null,"communication":null
        })
        .await?;
    let Some(link) = link else { return Ok(false) };
    let receipt = super::super::routing::digest(&format!("{}:{item}:{}", link.id, source.ask));
    Ok(link.consumed.contains(&receipt)
        || link
            .pending
            .iter()
            .chain(&link.in_flight)
            .any(|d| d.receipt == receipt))
}

fn plain(input: &str) -> String {
    // Neutralize remote chat formatting, clickable addresses and mentions.
    input.chars()
        .filter(|c| !matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        .map(|c|match c {
            '@'=>'＠','<'=>'＜','>'=>'＞','['=>'［',']'=>'］','`'=>'ˋ','*'=>'＊','_'=>'＿',
            '\\'=>'＼','#'=>'＃','~'=>'～','|'=>'｜','/'=>'／','.'=>'．',_=>c
        }).collect()
}

impl Preview {
    fn localized(&self, language: NoticeLanguage) -> String {
        use NoticeLanguage::*;
        let question = match (self.kind, language) {
            ("review", Simplified) => "请审核结果",
            ("review", Traditional) => "請審核結果",
            ("routing", Simplified) => "请选择执行者",
            ("routing", Traditional) => "請選擇執行者",
            ("decision", Simplified) => "需要你做决定",
            ("decision", Traditional) => "需要你做決定",
            _ => &self.question,
        };
        let suffix = if self.shortened {
            match language {
                English => " (shortened)",
                Simplified => "（已缩短）",
                Traditional => "（已縮短）",
            }
        } else {
            ""
        };
        format!("{question}{suffix}")
    }

    fn message(&self, count: usize, language: NoticeLanguage) -> String {
        use NoticeLanguage::*;
        let heading = match language {
            English if count > 1 => format!("{count} requests need you\n"),
            Simplified if count > 1 => format!("有 {count} 个请求等你处理\n"),
            Traditional if count > 1 => format!("有 {count} 個請求等你處理\n"),
            _ => String::new(),
        };
        let sender = match (self.sender_fallback, self.sender.as_str(), language) {
            (true, owners::MEMBER_SPEAKER, _) => owners::member_role(language),
            (true, "A workspace agent", Simplified) => "一位工作区智能体",
            (true, "A workspace agent", Traditional) => "一位工作區代理程式",
            (true, _, Simplified) => "工作区",
            (true, _, Traditional) => "工作區",
            _ => &self.sender,
        };
        let title = match (self.title_fallback, language) {
            (true, Simplified) => self.title.replacen("Workspace", "工作区", 1),
            (true, Traditional) => self.title.replacen("Workspace", "工作區", 1),
            _ => self.title.clone(),
        };
        format!(
            "{heading}{} · {}\n{}\n{}",
            plain(sender),
            plain(&title),
            plain(&self.localized(language)),
            self.url
        )
    }
}

fn due() -> Document {
    let mut q = open_filter();
    q.insert("chat_due", doc! {"$lte":DateTime::now()});
    q
}

// Revalidate each question independently. A failed lookup can postpone
// that row, but cannot suppress a healthy sibling or inflate the count.
async fn eligible(
    audience: &Audience<'_>,
    rows: &[Row],
    recovering: bool,
) -> AppResult<Option<(Preview, Vec<String>)>> {
    let db = &audience.state.db;
    let mut ids = Vec::new();
    let mut primary = None;
    let mut deferred = Vec::new();
    for row in rows {
        let source = row.source.workspace_ask.as_ref().ok_or_else(unavailable)?;
        if source.member != audience.member.as_str()
            || audience
                .state
                .guild
                .as_ref()
                .is_none_or(|cfg| cfg.runtime_id != source.runtime)
        {
            continue;
        }
        match audience.preview(source).await {
            Ok(None) => close(db, doc! {"_id":&row.id}).await?,
            Err(_) => deferred.push(&row.id),
            Ok(Some(view)) => match linked(db, row, &view).await {
                Ok(true) => {
                    db.collection::<Document>(COLLECTION)
                        .update_one(doc! {"_id":&row.id}, doc! {"$unset":{"chat_due":1}})
                        .await?;
                }
                Ok(false) => {
                    ids.push(row.id.clone());
                    primary.get_or_insert(view);
                }
                Err(_) => deferred.push(&row.id),
            },
        }
    }
    if !deferred.is_empty() {
        if !recovering {
            postpone(db, deferred).await?;
        }
        if primary.is_none() {
            return Err(unavailable());
        }
    }
    Ok(primary.map(|view| (view, ids)))
}

async fn postpone(db: &Database, ids: Vec<&String>) -> AppResult<()> {
    let mut filter = due();
    filter.insert("_id", doc! {"$in":ids});
    db.collection::<Document>(COLLECTION)
        .update_many(
            filter,
            doc! {"$set":{"chat_due":DateTime::from_chrono(Utc::now()+TimeDelta::seconds(30))}},
        )
        .await?;
    Ok(())
}

pub(super) async fn reserve(
    state: &AppState,
    dir: &Directory,
    posts: &dyn Transport,
    rows: &[Row],
) -> AppResult<Option<(Pending, String)>> {
    let db = &state.db;
    let first = &rows[0];
    let user = &first.user_id;
    let workspace = &first.source.id;
    let gate = key(&format!("chat:{user}:{workspace}"));
    let queue = db.collection::<Document>(COLLECTION);
    let mut filter = due();
    let candidates = rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
    filter.extend(doc! {"user_id":user,"source.id":workspace,"_id":{"$in":&candidates}});
    if !settings::get(db, user).await?.workspace_ask_chat {
        queue
            .update_many(filter, doc! {"$unset":{"chat_due":1}})
            .await?;
        return Ok(None);
    }
    if let Some(held) = queue
        .find_one(doc! {"_id":&gate,"$or":[{"next_at":{"$gt":DateTime::now()}},{"pending_at":{"$exists":true}}]})
        .await?
    {
        // A pending recovery still owns this gate after ten minutes.
        // Rotate new arrivals without repeating the workspace lookups.
        let next = *held.get_datetime("next_at").map_err(|_|unavailable())?;
        let when = if let Ok(at) = held.get_datetime("pending_at") {
            next.max(*at).max(DateTime::from_chrono(Utc::now() + TimeDelta::seconds(30)))
        } else {
            next
        };
        queue
            .update_many(
                filter,
                doc! {"$set":{"chat_due":when}},
            )
            .await?;
        return Ok(None);
    }
    // If the rest of the first minute's burst is still young, wait for
    // its last member. Never include a question that might close in 60s.
    let mut young = open_filter();
    young.extend(doc! {
        "user_id":user,"source.id":workspace,"chat_due":{"$gt":DateTime::now()},
        "created_at":{"$gt":DateTime::from_chrono(Utc::now()-TimeDelta::minutes(1)),"$lt":DateTime::from_chrono(first.created_at+TimeDelta::minutes(1))}
    });
    if let Some(last) = queue.find_one(young).sort(doc! {"chat_due":-1}).await? {
        let when = last.get_datetime("chat_due").map_err(|_| unavailable())?;
        queue
            .update_many(filter, doc! {"$set":{"chat_due":when}})
            .await?;
        return Ok(None);
    }
    let source = first
        .source
        .workspace_ask
        .as_ref()
        .ok_or_else(unavailable)?;
    let Some(audience) = Audience::open(state, dir, user, workspace, source).await? else {
        close(db, doc! {"_id":{"$in":candidates}}).await?;
        return Ok(None);
    };
    let Some((view, ids)) = eligible(&audience, rows, false).await? else {
        return Ok(None);
    };
    let (agent, destination) = if let Some(id) = audience.coordinator().await? {
        (
            team::agent(db, user, &id).await?,
            posts.destination(state, user, &id).await?,
        )
    } else {
        (team::ensure_nyxbot(db, user).await?, None)
    };
    if agent.user_id != *user {
        return Err(unavailable());
    }
    let home = Box::pin(team::home_thread_for(
        db,
        &state.encryption_keys,
        user,
        &agent,
    ))
    .await?;
    let language = destination
        .as_ref()
        .map(|d| d.language)
        .or(home.workspace_notice_language)
        .unwrap_or_default();
    let text = view.message(ids.len(), language);
    let source = rows
        .iter()
        .find(|row| row.id == ids[0])
        .and_then(|row| row.source.workspace_ask.as_ref())
        .ok_or_else(unavailable)?;
    let notice = assistant_message::WorkspaceAskNotice {
        workspace: workspace.clone(),
        item: source.item.clone(),
        ask: source.ask.clone(),
        count: ids.len() as u32,
        kind: view.kind.into(),
        sender: view.sender,
        title: view.title,
        question: view.question,
        shortened: view.shortened,
        sender_fallback: view.sender_fallback,
        title_fallback: view.title_fallback,
    };
    let occurrence = Uuid::new_v4().to_string();
    let now = Utc::now();
    let mut claim = doc! {"_id":&gate,"kind":GATE,"user_id":user,"workspace":workspace,
    "next_at":DateTime::from_chrono(now+TimeDelta::minutes(10)),
    "expires_at":DateTime::from_chrono(now+TimeDelta::days(1))};
    if let Some(dest) = destination {
        claim.extend(doc!{"rows":&ids,"occurrence":&occurrence,"agent":&agent.id,"home":&home.id,
            "pending_at":DateTime::from_chrono(now),"destination":bson::to_bson(&dest).map_err(|_|unavailable())?});
    }
    let mut thread = team::thread_filter_for(user, &agent);
    thread
        .extend(doc! {"_id":&home.id,"channel":null,"gallery_skill":null,"gallery_skillset":null});
    let mut selected = due();
    selected.extend(doc! {"user_id":user,"_id":{"$in":&ids}});
    let agent_filter =
        doc! {"_id":&agent.id,"user_id":user,"destroyed_at":null,"home_conversation_id":&home.id};
    let reservation = Reservation {
        user,
        claim,
        thread,
        selected,
        agent_filter,
        text,
        occurrence,
        notice,
    };
    let committed =
        transaction_service::run_db_only(db, &(db, &reservation), |tx, (db, notice)| {
            Box::pin(notice.commit(db, tx))
        })
        .await?;
    if committed && reservation.claim.contains_key("destination") {
        let pending = bson::from_document(reservation.claim).map_err(|_| unavailable())?;
        return Ok(Some((pending, reservation.text)));
    }
    Ok(None)
}

struct Reservation<'a> {
    user: &'a str,
    claim: Document,
    thread: Document,
    selected: Document,
    agent_filter: Document,
    text: String,
    occurrence: String,
    notice: assistant_message::WorkspaceAskNotice,
}

impl Reservation<'_> {
    async fn commit(&self, db: &Database, tx: &mut mongodb::ClientSession) -> AppResult<bool> {
        let user = self.user;
        erasure_admission::fence_in_session(db, user, tx).await?;
        let disabled = db
            .collection::<Document>(assistant_settings::COLLECTION_NAME)
            .find_one(doc! {"_id":user,"workspace_ask_chat":false})
            .session(&mut *tx)
            .await?;
        if disabled.is_some() {
            return Ok(false);
        }
        let agent = db
            .collection::<Document>(assistant_agent::COLLECTION_NAME)
            .find_one(self.agent_filter.clone())
            .projection(doc! {"_id":1})
            .session(&mut *tx)
            .await?;
        if agent.is_none() {
            return Err(unavailable());
        }

        let queue = db.collection::<Document>(COLLECTION);
        let id = self.claim.get_str("_id").map_err(|_| unavailable())?;
        let held = queue
            .find_one(doc! {"_id":id,"$or":[{"next_at":{"$gt":DateTime::now()}},{"pending_at":{"$exists":true}}]})
            .session(&mut *tx)
            .await?;
        if held.is_some() {
            return Ok(false);
        }
        queue
            .replace_one(doc! {"_id":id}, &self.claim)
            .upsert(true)
            .session(&mut *tx)
            .await?;
        let consumed = queue
            .update_many(self.selected.clone(), doc! {"$unset":{"chat_due":1}})
            .session(&mut *tx)
            .await?;
        if consumed.matched_count != u64::from(self.notice.count) {
            return Err(unavailable());
        }

        let home = db
            .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
            .find_one_and_update(
                self.thread.clone(),
                doc! {"$inc":{"message_count":1_i64},"$currentDate":{"updated_at":true}},
            )
            .session(&mut *tx)
            .await?
            .ok_or_else(unavailable)?;
        if !requester::private(&home, false)
            || crate::services::assistant_nyxagent::is_phone_call_conversation(&home)
        {
            return Err(unavailable());
        }
        db.collection::<Document>(assistant_message::COLLECTION_NAME)
            .insert_one(doc! {
                "_id":&self.occurrence,"user_id":user,"conversation_id":home.id,
                "turn_id":&self.occurrence,"seq":home.message_count+1,
                "role":"event","origin":"event","status":"completed","created_at":DateTime::now(),
                "turn_metadata":{"workspace_ask":bson::to_document(&self.notice).map_err(|_|unavailable())?},
                "text":&self.text,"activities":[],"activity_total":0_i64,"attachments":[]
            })
            .session(tx)
            .await?;
        Ok(true)
    }
}

async fn recover_text(state: &AppState, dir: &Directory, p: &Pending) -> AppResult<Option<String>> {
    let mut filter = open_filter();
    filter.extend(doc! {"user_id":&p.user_id,"source.id":&p.workspace,"_id":{"$in":&p.rows}});
    let mut rows: Vec<Row> = state
        .db
        .collection(COLLECTION)
        .find(filter)
        .await?
        .try_collect()
        .await?;
    rows.sort_by_key(|row| p.rows.iter().position(|id| *id == row.id));
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let source = first
        .source
        .workspace_ask
        .as_ref()
        .ok_or_else(unavailable)?;
    let Some(audience) = Audience::open(state, dir, &p.user_id, &p.workspace, source).await? else {
        return Ok(None);
    };
    if audience.coordinator().await?.as_ref() != Some(&p.agent) {
        return Ok(None);
    }
    Ok(eligible(&audience, &rows, true)
        .await?
        .map(|(view, ids)| view.message(ids.len(), p.destination.language)))
}

async fn deliver(
    state: &AppState,
    dir: &Directory,
    posts: &dyn Transport,
    p: Pending,
    fresh: Option<String>,
) -> AppResult<()> {
    let db = &state.db;
    let queue = db.collection::<Document>(COLLECTION);
    let mut gate = doc! {"_id":key(&format!("chat:{}:{}",p.user_id,p.workspace)),
    "occurrence":&p.occurrence,"pending_at":p.pending_at};
    // Rotate before slow I/O, even if the whole sweep is cancelled.
    let delay = TimeDelta::seconds(30 << p.attempts.min(5));
    let retry = DateTime::from_chrono(Utc::now() + delay);
    if queue
        .update_one(
            gate.clone(),
            doc! {"$set":{"pending_at":retry},"$inc":{"attempts":1}},
        )
        .await?
        .matched_count
        == 0
    {
        return Ok(());
    }
    gate.insert("pending_at", retry);
    let saved = db.collection::<Document>(assistant_message::COLLECTION_NAME)
        .find_one(doc! {"_id":&p.occurrence,"user_id":&p.user_id,"conversation_id":&p.home,"role":"event"})
        .projection(doc! {"_id":1}).await?;
    let text = if saved.is_none() || !settings::get(db, &p.user_id).await?.workspace_ask_chat {
        None
    } else if fresh.is_some() {
        // The just-committed reservation already checked every source.
        fresh
    } else {
        Box::pin(recover_text(state, dir, &p)).await?
    };
    if let Some(text) = text
        && queue
            .update_one(
                gate.clone(),
                doc! {"$max":{"next_at":DateTime::from_chrono(Utc::now()+TimeDelta::minutes(10))}},
            )
            .await?
            .matched_count
            == 1
    {
        let result = posts
            .send(
                state,
                Post {
                    user: &p.user_id,
                    agent: &p.agent,
                    destination: &p.destination,
                    text: &text,
                    occurrence: &p.occurrence,
                },
            )
            .await;
        // Only a definite refusal can retry. The same occurrence keeps
        // per-part planner receipts authoritative even after a crash.
        if let Err(error) = result
            && let Some(seconds) = error.retry_after_seconds()
        {
            let after =
                DateTime::from_chrono(Utc::now() + delay.max(TimeDelta::seconds(seconds as i64)));
            queue
                .update_one(gate, doc! {"$max":{"pending_at":after}})
                .await?;
            return Ok(());
        }
    }
    queue.update_one(gate,
        doc! {"$unset":{"pending_at":1,"attempts":1,"destination":1,"rows":1,"home":1,"agent":1,"occurrence":1}}
    ).await?;
    Ok(())
}

pub(super) async fn sweep(
    state: &AppState,
    dir: &Directory,
    posts: &dyn Transport,
) -> AppResult<()> {
    // Snapshot before creating new reservations. Never recover a post
    // twice in the same pass. Each check spends one of the 64 ask slots.
    let mut pending = state
        .db
        .collection::<Pending>(COLLECTION)
        .find(doc! {"kind":GATE,"pending_at":{"$lte":DateTime::now()}})
        .sort(doc! {"pending_at":1})
        .limit(BATCH)
        .await?;
    let mut budget = BATCH as usize;
    let mut jobs = Vec::new();
    while let Some(p) = pending.try_next().await? {
        if p.rows.len() > budget {
            break;
        }
        budget -= p.rows.len();
        jobs.push(Box::pin(deliver(state, dir, posts, p, None)));
    }
    let recover = async {
        let mut result = Ok(());
        let mut work = stream::iter(jobs).buffer_unordered(2);
        while let Some(done) = work.next().await {
            result = result.and(done);
        }
        result
    };
    let (old, new) = tokio::join!(recover, Box::pin(reserve_due(state, dir, posts)));
    old.and(new)
}

async fn reserve_due(state: &AppState, dir: &Directory, posts: &dyn Transport) -> AppResult<()> {
    let db = &state.db;
    let mut result = Ok(());
    let rows: Vec<Row> = db
        .collection(COLLECTION)
        .find(due())
        .sort(doc! {"chat_due":1,"_id":1})
        .limit(BATCH)
        .await?
        .try_collect()
        .await?;
    let mut groups = BTreeMap::new();
    for row in rows {
        if let Some(r) = &row.source.workspace_ask {
            groups
                .entry((
                    row.user_id.clone(),
                    row.source.id.clone(),
                    r.runtime.clone(),
                    r.member.clone(),
                ))
                .or_insert_with(Vec::new)
                .push(row);
        }
    }
    for rows in groups.into_values() {
        match Box::pin(reserve(state, dir, posts, &rows)).await {
            Ok(Some((pending, text))) => {
                result =
                    result.and(Box::pin(deliver(state, dir, posts, pending, Some(text))).await);
            }
            Ok(None) => {}
            Err(error) => {
                postpone(db, rows.iter().map(|r| &r.id).collect()).await?;
                result = Err(error);
            }
        }
    }
    result
}
