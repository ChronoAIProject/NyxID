//! The only durable copy of the message is the owner's private transcript.
//! A post key belongs to one try. Only individual questions can be retried.
use super::*;
use crate::models::{
    assistant_agent,
    assistant_conversation::{self, AssistantConversation},
    assistant_message, assistant_settings, guild_link,
};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout, timeout_at};

const GATE: &str = "workspace_ask_chat";

const PREPARE: Duration = Duration::from_secs(6);
const SEND: Duration = Duration::from_secs(6);
const MAX_TRIES: i32 = 12;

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

// This short-lived fence carries no payload, question list or retry state.
// After a crash we settle it against the first receipt, never send from it.
#[derive(Serialize, Deserialize)]
struct Gate {
    #[serde(rename = "_id")]
    id: String,
    user_id: String,
    workspace: String,
    occurrence: String,
    pending_at: DateTime,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    home: String,
    #[serde(default)]
    language: NoticeLanguage,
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

fn held(id: &str) -> Document {
    doc! {"_id":id,"$or":[{"next_at":{"$gt":DateTime::now()}},{"pending_at":{"$exists":true}}]}
}

fn due() -> Document {
    let mut q = open_filter();
    q.insert("chat_due", doc! {"$lte":DateTime::now()});
    q
}

async fn check(audience: &Audience<'_>, row: &Row) -> AppResult<Option<Preview>> {
    let db = &audience.state.db;
    let source = row.source.workspace_ask.as_ref().ok_or_else(unavailable)?;
    if source.member != audience.member.as_str()
        || audience
            .state
            .guild
            .as_ref()
            .is_none_or(|cfg| cfg.runtime_id != source.runtime)
    {
        return Ok(None);
    }
    let Some(view) = audience.preview(source).await? else {
        close(db, doc! {"_id":&row.id}).await?;
        return Ok(None);
    };
    if linked(db, row, &view).await? {
        db.collection::<Document>(COLLECTION)
            .update_one(
                doc! {"_id":&row.id},
                doc! {"$unset":{"chat_due":1,"chat_cutoffs":1}},
            )
            .await?;
        return Ok(None);
    }
    Ok(Some(view))
}

// Every row advances from its own count, including rows that could not
// be checked. A provider delay is a floor. The twelfth failure is final.
fn retry(floor: DateTime) -> Vec<Document> {
    let wait = doc! {"$arrayElemAt":[[30,60,120,240,480,960],{"$min":[5,{"$subtract":["$chat_tries",1]}]}]};
    vec![
        doc! {"$set":{"chat_tries":{"$add":[{"$ifNull":["$chat_tries",0]},1]}}},
        doc! {"$set":{"chat_try":"$$REMOVE","chat_cutoffs":"$$REMOVE","chat_due":{"$cond":[
            {"$gte":["$chat_tries",MAX_TRIES]},"$$REMOVE",
            {"$max":[floor,{"$dateAdd":{"startDate":DateTime::now(),"unit":"second","amount":wait}}]}
        ]}}},
    ]
}

async fn postpone(db: &Database, ids: Vec<&String>, cutoff: Option<DateTime>) -> AppResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut filter = open_filter();
    filter.insert("_id", doc! {"$in":ids});
    if let Some(at) = cutoff {
        // The first interruption leaves the provisional time in place.
        filter.extend(doc! {"chat_due":at,"chat_cutoffs":{"$gte":2}});
    } else {
        filter.insert("chat_cutoffs", doc! {"$exists":true});
    }
    db.collection::<Document>(COLLECTION)
        .update_many(filter, retry(cutoff.unwrap_or_else(DateTime::now)))
        .await?;
    Ok(())
}

// Keep completed checks in the original order and charge interruptions
// only to the questions we could not finish.
async fn eligible(
    audience: &Audience<'_>,
    rows: &[Row],
    until: Instant,
    rotated: DateTime,
) -> AppResult<Option<(Preview, Vec<String>)>> {
    let jobs = rows
        .iter()
        .enumerate()
        .map(|(i, row)| async move {
            (
                i,
                timeout(Duration::from_secs(2), Box::pin(check(audience, row))).await,
            )
        })
        .collect::<Vec<_>>();
    let mut checks = stream::iter(jobs).buffer_unordered(8);
    let mut ready = BTreeMap::new();
    let mut failed = Vec::new();
    let mut unfinished = rows.iter().map(|r| Some(&r.id)).collect::<Vec<_>>();
    while let Ok(Some((i, result))) = timeout_at(until, checks.next()).await {
        unfinished[i] = None;
        match result {
            Ok(Ok(Some(view))) => {
                ready.insert(i, view);
            }
            Ok(Ok(None)) => {}
            _ => failed.push(&rows[i].id),
        }
    }
    let db = &audience.state.db;
    postpone(db, failed, None).await?;
    postpone(
        db,
        unfinished.into_iter().flatten().collect(),
        Some(rotated),
    )
    .await?;
    let ids = ready.keys().map(|i| rows[*i].id.clone()).collect();
    Ok(ready.into_values().next().map(|view| (view, ids)))
}

pub(super) async fn reserve(
    state: &AppState,
    dir: &Directory,
    posts: &dyn Transport,
    rows: &[Row],
    until: Instant,
) -> AppResult<Option<Attempt>> {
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
            .update_many(filter, doc! {"$unset":{"chat_due":1,"chat_cutoffs":1}})
            .await?;
        return Ok(None);
    }
    if let Some(held) = queue.find_one(held(&gate)).await? {
        let Ok(when) = held.get_datetime("next_at") else {
            return Ok(None);
        };
        queue
            .update_many(filter, doc! {"$set":{"chat_due":when}})
            .await?;
        return Ok(None);
    }
    // If the rest of the first minute's burst is still young, wait for
    // its last member. Never include a question that might close in 60s.
    let mut young = open_filter();
    young.extend(doc! {
        "user_id":user,"source.id":workspace,"chat_tries":null,"chat_cutoffs":null,"chat_due":{"$gt":DateTime::now()},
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
    // Save the rotation before any remote read. A completed check or
    // claim clears the provisional cutoff count for that question.
    let rotated = DateTime::from_chrono(Utc::now() + TimeDelta::seconds(60));
    let moved = queue
        .update_many(
            filter,
            doc! {
                "$set":{"chat_due":rotated},"$inc":{"chat_cutoffs":1}
            },
        )
        .await?;
    if moved.matched_count == 0 {
        return Ok(None);
    }
    let prepare = async {
        let Some(audience) = Audience::open(state, dir, user, workspace, source).await? else {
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
        Ok(Some((audience, agent, destination, home)))
    };
    let Ok(prepared) = timeout_at(until, Box::pin(prepare)).await else {
        postpone(db, candidates.iter().collect(), Some(rotated)).await?;
        return Ok(None);
    };
    let Some((audience, agent, destination, home)) = prepared? else {
        close(db, doc! {"_id":{"$in":candidates}}).await?;
        return Ok(None);
    };
    // Home delivery has no external send. Spend that time checking rows.
    let cutoff = if destination.is_some() {
        until
    } else {
        until + SEND
    };
    let Some((view, ids)) = eligible(&audience, rows, cutoff, rotated).await? else {
        return Ok(None);
    };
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
    let gate = Gate {
        id: gate,
        user_id: user.clone(),
        workspace: workspace.clone(),
        occurrence: Uuid::new_v4().to_string(),
        pending_at: DateTime::from_chrono(Utc::now() + TimeDelta::seconds(30)),
        agent: agent.id,
        home: home.id,
        language,
    };
    let mut selected = open_filter();
    selected.extend(doc! {"user_id":user,"_id":{"$in":&ids},"chat_due":rotated});
    let attempt = Attempt {
        gate,
        destination,
        text,
        notice,
    };
    let claimed =
        transaction_service::run_db_only(db, &(db, &attempt, selected), |tx, (db, a, selected)| {
            Box::pin(a.claim(db, tx, selected))
        })
        .await?;
    Ok((claimed && attempt.destination.is_some()).then_some(attempt))
}

pub(super) struct Attempt {
    gate: Gate,
    destination: Option<Destination>,
    text: String,
    notice: assistant_message::WorkspaceAskNotice,
}

impl Attempt {
    async fn claim(
        &self,
        db: &Database,
        tx: &mut mongodb::ClientSession,
        selected: &Document,
    ) -> AppResult<bool> {
        let user = &self.gate.user_id;
        erasure_admission::fence_in_session(db, user, tx).await?;
        let disabled = db
            .collection::<Document>(assistant_settings::COLLECTION_NAME)
            .find_one(doc! {"_id":user,"workspace_ask_chat":false})
            .session(&mut *tx)
            .await?;
        if disabled.is_some() {
            return Ok(false);
        }
        let home = self
            .gate
            .private_thread(db, tx)
            .await?
            .ok_or_else(unavailable)?;

        let queue = db.collection::<Document>(COLLECTION);
        let id = &self.gate.id;
        if queue.find_one(held(id)).session(&mut *tx).await?.is_some() {
            return Ok(false);
        }
        let external = self.destination.is_some();
        let (claim, update) = if external {
            let mut claim = bson::to_document(&self.gate).map_err(|_| unavailable())?;
            claim.insert("kind", GATE);
            (
                claim,
                doc! {"$set":{"chat_try":&self.gate.occurrence},"$unset":{"chat_due":1,"chat_cutoffs":1}},
            )
        } else {
            (
                self.gate.cooldown(),
                doc! {"$unset":{"chat_due":1,"chat_cutoffs":1}},
            )
        };
        queue
            .replace_one(doc! {"_id":id}, claim)
            .upsert(true)
            .session(&mut *tx)
            .await?;
        let consumed = queue
            .update_many(selected.clone(), update)
            .session(&mut *tx)
            .await?;
        if consumed.matched_count != u64::from(self.notice.count) {
            return Err(unavailable());
        }
        if !external {
            self.gate.record(db, tx, &home, Some(self)).await?;
        }
        Ok(true)
    }

    pub(super) async fn deliver(
        &self,
        state: &AppState,
        posts: &dyn Transport,
        latest: Instant,
    ) -> AppResult<()> {
        let result = if Instant::now() <= latest {
            use crate::services::channel_platform::track_provider_attempt;
            use std::sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
            };
            let started = Arc::new(AtomicBool::new(false));
            let send = posts.send(
                state,
                Post {
                    user: &self.gate.user_id,
                    agent: &self.gate.agent,
                    destination: self.destination.as_ref().ok_or_else(unavailable)?,
                    text: &self.text,
                    occurrence: &self.gate.occurrence,
                },
            );
            // Allow an in-flight request to finish on the same future.
            // The durable first-part receipt alone decides whether to retry.
            let mut post = std::pin::pin!(track_provider_attempt(started.clone(), send));
            match timeout(PREPARE, &mut post).await {
                Ok(result) => Some(result),
                Err(_) if started.load(Ordering::Relaxed) => timeout(SEND, post).await.ok(),
                Err(_) => None,
            }
        } else {
            None
        };
        self.gate.settle(&state.db, Some(self), result).await
    }
}

fn private_home(home: &AssistantConversation) -> bool {
    requester::private(home, false)
        && !crate::services::assistant_nyxagent::is_phone_call_conversation(home)
}

impl Gate {
    async fn private_thread(
        &self,
        db: &Database,
        tx: &mut mongodb::ClientSession,
    ) -> AppResult<Option<AssistantConversation>> {
        let user = &self.user_id;
        let Some(agent) = db
            .collection::<assistant_agent::AssistantAgent>(assistant_agent::COLLECTION_NAME)
            .find_one(doc! {
                "_id": &self.agent, "user_id": user,
                "destroyed_at": null, "home_conversation_id": &self.home,
            })
            .session(&mut *tx)
            .await?
        else {
            return Ok(None);
        };
        let mut filter = team::thread_filter_for(user, &agent);
        filter.extend(
            doc! {"_id":&self.home,"channel":null,"gallery_skill":null,"gallery_skillset":null},
        );
        Ok(db
            .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
            .find_one(filter)
            .session(tx)
            .await?
            .filter(private_home))
    }

    async fn record(
        &self,
        db: &Database,
        tx: &mut mongodb::ClientSession,
        home: &AssistantConversation,
        attempt: Option<&Attempt>,
    ) -> AppResult<()> {
        db.collection::<Document>(assistant_conversation::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&home.id, "user_id":&self.user_id},
                doc! {"$inc":{"message_count":1_i64},"$currentDate":{"updated_at":true}},
            )
            .session(&mut *tx)
            .await?;
        let mut event = doc! {
            "_id":&self.occurrence,"user_id":&self.user_id,"conversation_id":&home.id,
            "turn_id":&self.occurrence,"seq":home.message_count+1,
            "role":"event","origin":"event","status":"completed","created_at":DateTime::now(),
            "activities":[],"activity_total":0_i64,"attachments":[]
        };
        let text = if let Some(a) = attempt {
            event.insert(
                "turn_metadata",
                doc! {"workspace_ask":bson::to_document(&a.notice).map_err(|_|unavailable())?},
            );
            a.text.as_str()
        } else {
            match self.language {
                NoticeLanguage::English => "A workspace reminder was sent.",
                NoticeLanguage::Simplified => "已发送一条工作区提醒。",
                NoticeLanguage::Traditional => "已傳送一則工作區提醒。",
            }
        };
        event.insert("text", text);
        db.collection::<Document>(assistant_message::COLLECTION_NAME)
            .insert_one(event)
            .session(tx)
            .await?;
        Ok(())
    }

    fn cooldown(&self) -> Document {
        let now = Utc::now();
        doc! {"_id":&self.id,"kind":GATE,"user_id":&self.user_id,"workspace":&self.workspace,
        "next_at":DateTime::from_chrono(now+TimeDelta::minutes(10)),
        "expires_at":DateTime::from_chrono(now+TimeDelta::days(1))}
    }

    async fn settle(
        &self,
        db: &Database,
        attempt: Option<&Attempt>,
        result: Option<AppResult<()>>,
    ) -> AppResult<()> {
        let sent = matches!(result, Some(Ok(())));
        let delay = result
            .and_then(Result::err)
            .and_then(|e| e.retry_after_seconds())
            .unwrap_or_default();
        let floor = DateTime::from_chrono(Utc::now() + TimeDelta::seconds(delay as i64));
        transaction_service::run_db_only(db, &(db, self, attempt), |tx, &(db, gate, attempt)| {
            Box::pin(gate.finish(db, tx, attempt, sent, floor))
        })
        .await
    }

    async fn finish(
        &self,
        db: &Database,
        tx: &mut mongodb::ClientSession,
        attempt: Option<&Attempt>,
        sent: bool,
        mut floor: DateTime,
    ) -> AppResult<()> {
        use crate::models::channel_text_delivery::{self, ChannelTextDelivery, TextPartState};
        let queue = db.collection::<Document>(COLLECTION);
        let fence = doc! {"_id":&self.id,"occurrence":&self.occurrence};
        let Some(active) = queue.find_one(fence.clone()).session(&mut *tx).await? else {
            return Ok(());
        };
        // The first part must be sent before any suffix can start. Its
        // transition to Sending writes this same gate in the same transaction.
        let mut retryable = false;
        if !sent {
            let plan = db
                .collection::<ChannelTextDelivery>(channel_text_delivery::COLLECTION_NAME)
                .find_one(doc! {"user_id":&self.user_id,"source_id":&self.occurrence})
                .session(&mut *tx)
                .await?;
            retryable = match plan {
                None => !active.contains_key("effect_at"),
                Some(plan) => {
                    if let Some(at) = plan.retry_at {
                        floor = floor.max(DateTime::from_chrono(at));
                    }
                    plan.parts.first().is_some_and(|part| {
                        matches!(part.state, TextPartState::Pending | TextPartState::Refused)
                    })
                }
            };
        }
        let filter = doc! {"user_id":&self.user_id,"source.id":&self.workspace,"source.type":SOURCE,
        "chat_try":&self.occurrence,"resolved_at":null};
        if retryable {
            queue.delete_one(fence).session(&mut *tx).await?;
            queue.update_many(filter, retry(floor)).session(tx).await?;
        } else {
            queue
                .replace_one(fence, self.cooldown())
                .session(&mut *tx)
                .await?;
            queue
                .update_many(filter, doc! {"$unset":{"chat_try":1}})
                .session(&mut *tx)
                .await?;
            // A competing settlement loses the gate write. Never recreate
            // a deleted home or redirect the receipt to another thread.
            erasure_admission::fence_in_session(db, &self.user_id, tx).await?;
            if let Some(home) = self.private_thread(db, tx).await? {
                self.record(db, tx, &home, attempt).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) async fn sweep(
    state: &AppState,
    dir: &Directory,
    posts: &dyn Transport,
) -> AppResult<()> {
    sweep_until(state, dir, posts, Instant::now() + Duration::from_secs(25)).await
}

pub(super) async fn sweep_until(
    state: &AppState,
    dir: &Directory,
    posts: &dyn Transport,
    deadline: Instant,
) -> AppResult<()> {
    let db = &state.db;
    let mut result = Ok(());
    // The pass cannot cancel a post on the last tick of its own timer.
    // Leave one second on each side for the claim and its settlement.
    let latest = deadline - PREPARE - SEND - Duration::from_secs(1);
    let until = latest - Duration::from_secs(1);
    let mut interrupted = db
        .collection::<Gate>(COLLECTION)
        .find(doc! {"kind":GATE,"pending_at":{"$lte":DateTime::now()}})
        .sort(doc! {"pending_at":1})
        .limit(BATCH)
        .await?;
    while let Some(gate) = interrupted.try_next().await? {
        result = result.and(gate.settle(db, None, None).await);
    }
    let rows: Vec<Row> = db
        .collection(COLLECTION)
        .find(due())
        .sort(doc! {"chat_due":1,"_id":1})
        .limit(BATCH)
        .await?
        .try_collect()
        .await?;
    // Group in due order so a lexically earlier workspace cannot keep
    // moving ahead of groups cut short by the deadline.
    let mut groups: Vec<Vec<Row>> = Vec::new();
    let mut positions = BTreeMap::new();
    for row in rows {
        if let Some(r) = &row.source.workspace_ask {
            let key = (
                row.user_id.clone(),
                row.source.id.clone(),
                r.runtime.clone(),
                r.member.clone(),
            );
            let index = positions.entry(key).or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[*index].push(row);
        }
    }
    for rows in groups {
        if Instant::now() >= until {
            break;
        }
        match Box::pin(reserve(state, dir, posts, &rows, until)).await {
            Ok(Some(attempt)) => {
                result = result.and(Box::pin(attempt.deliver(state, posts, latest)).await)
            }
            Ok(None) => {}
            Err(_) => {
                postpone(db, rows.iter().map(|r| &r.id).collect(), None).await?;
                result = Err(unavailable());
            }
        }
    }
    result
}
