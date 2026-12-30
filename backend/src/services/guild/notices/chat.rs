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
struct Pending {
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
        format!(
            "{heading}{} · {}\n{}\n{}",
            plain(&self.sender),
            plain(&self.title),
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

pub(super) async fn reserve(
    state: &AppState,
    dir: &Directory,
    posts: &dyn Transport,
    rows: &[Row],
) -> AppResult<()> {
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
        return Ok(());
    }
    if let Some(held) = queue
        .find_one(doc! {"_id":&gate,"next_at":{"$gt":DateTime::now()}})
        .await?
    {
        queue
            .update_many(
                filter,
                doc! {"$set":{"chat_due":held.get_datetime("next_at").map_err(|_|unavailable())?}},
            )
            .await?;
        return Ok(());
    }
    // If the rest of the first minute's burst is still young, wait for
    // its last member. Never include a question that might close in 60s.
    let mut young = open_filter();
    young.extend(doc! {
        "user_id":user,"source.id":workspace,"chat_due":{"$gt":DateTime::now()},
        "created_at":{"$lt":DateTime::from_chrono(first.created_at+TimeDelta::minutes(1))}
    });
    if let Some(last) = queue.find_one(young).sort(doc! {"chat_due":-1}).await? {
        let when = last.get_datetime("chat_due").map_err(|_| unavailable())?;
        queue
            .update_many(filter, doc! {"$set":{"chat_due":when}})
            .await?;
        return Ok(());
    }
    let source = first
        .source
        .workspace_ask
        .as_ref()
        .ok_or_else(unavailable)?;
    let Some(audience) = Audience::open(state, dir, user, workspace, source).await? else {
        return close(db, doc! {"_id":{"$in":candidates}}).await;
    };
    let mut ids = Vec::new();
    let mut primary = None;
    for row in rows {
        let Some(view) = audience
            .preview(row.source.workspace_ask.as_ref().ok_or_else(unavailable)?)
            .await?
        else {
            close(db, doc! {"_id":&row.id}).await?;
            continue;
        };
        if linked(db, row, &view).await? {
            queue
                .update_one(doc! {"_id":&row.id}, doc! {"$unset":{"chat_due":1}})
                .await?;
            continue;
        }
        ids.push(row.id.clone());
        primary.get_or_insert(view);
    }
    let Some(view) = primary else { return Ok(()) };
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
        count: ids.len() as u64,
    };
    transaction_service::run_db_only(db, &(db, reservation), |tx, (db, notice)| {
        Box::pin(notice.commit(db, tx))
    })
    .await
}

struct Reservation<'a> {
    user: &'a str,
    claim: Document,
    thread: Document,
    selected: Document,
    agent_filter: Document,
    text: String,
    occurrence: String,
    count: u64,
}

impl Reservation<'_> {
    async fn commit(&self, db: &Database, tx: &mut mongodb::ClientSession) -> AppResult<()> {
        let user = self.user;
        erasure_admission::fence_in_session(db, user, tx).await?;
        let disabled = db
            .collection::<Document>(assistant_settings::COLLECTION_NAME)
            .find_one(doc! {"_id":user,"workspace_ask_chat":false})
            .session(&mut *tx)
            .await?;
        if disabled.is_some() {
            return Ok(());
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
            return Ok(());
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
        if consumed.matched_count != self.count {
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
                "text":&self.text,"activities":[],"activity_total":0_i64,"attachments":[]
            })
            .session(tx)
            .await?;
        Ok(())
    }
}

async fn resume(
    state: &AppState,
    dir: &Directory,
    posts: &dyn Transport,
    p: &Pending,
) -> AppResult<()> {
    let db = &state.db;
    let user = &p.user_id;
    if !settings::get(db, user).await?.workspace_ask_chat {
        return Ok(());
    }
    let mut filter = open_filter();
    filter.extend(doc!{"user_id":user,"source.id":&p.workspace,"_id":p.rows.first().ok_or_else(unavailable)?});
    let Some(row) = db.collection::<Row>(COLLECTION).find_one(filter).await? else {
        return Ok(());
    };
    let source = row.source.workspace_ask.as_ref().ok_or_else(unavailable)?;
    let Some(audience) = Audience::open(state, dir, user, &p.workspace, source).await? else {
        return Ok(());
    };
    if audience.coordinator().await?.as_ref() != Some(&p.agent) {
        return Ok(());
    }
    let Some(view) = audience.preview(source).await? else {
        return Ok(());
    };
    let text = view.message(p.rows.len(), p.destination.language);
    let saved = db
        .collection::<Document>(assistant_message::COLLECTION_NAME)
        .find_one(doc! {"_id":&p.occurrence,"user_id":user,"conversation_id":&p.home})
        .projection(doc! {"text":1})
        .await?;
    if saved.as_ref().and_then(|d| d.get_str("text").ok()) != Some(text.as_str()) {
        return Ok(());
    }
    // A late recovery must also leave ten minutes before the next post.
    if db
        .collection::<Document>(COLLECTION)
        .update_one(
            doc! {"_id":key(&format!("chat:{user}:{}",p.workspace)),
            "occurrence":&p.occurrence,"pending_at":p.pending_at},
            doc! {"$max":{"next_at":DateTime::from_chrono(Utc::now()+TimeDelta::minutes(10))}},
        )
        .await?
        .matched_count
        == 1
    {
        // A lost result cannot select a second chat or repeat an uncertain
        // part. A crash here can only resume this exact planner occurrence.
        let _ = posts
            .send(
                state,
                Post {
                    user,
                    agent: &p.agent,
                    destination: &p.destination,
                    text: &text,
                    occurrence: &p.occurrence,
                },
            )
            .await;
    }
    Ok(())
}

pub(super) async fn sweep(
    state: &AppState,
    dir: &Directory,
    posts: &dyn Transport,
) -> AppResult<()> {
    let db = &state.db;
    // Recover a previously reserved post before another burst can replace
    // its gate, including when the outage lasted longer than ten minutes.
    let started = DateTime::now();
    let mut result = deliver(state, dir, posts, doc! {"$lt":started}).await;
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
        if let Err(error) = Box::pin(reserve(state, dir, posts, &rows)).await {
            // A broken workspace must not occupy the oldest batch forever.
            let mut filter = due();
            filter.insert(
                "_id",
                doc! {"$in":rows.iter().map(|r|&r.id).collect::<Vec<_>>()},
            );
            db.collection::<Document>(COLLECTION)
                .update_many(
                    filter,
                    doc! {
                        "$set":{"chat_due":DateTime::from_chrono(Utc::now()+TimeDelta::seconds(30))}
                    },
                )
                .await?;
            result = Err(error);
        }
    }
    // The second pass handles only newly reserved posts.
    result.and(
        deliver(
            state,
            dir,
            posts,
            doc! {"$gte":started,"$lte":DateTime::now()},
        )
        .await,
    )
}

async fn deliver(
    state: &AppState,
    dir: &Directory,
    posts: &dyn Transport,
    window: Document,
) -> AppResult<()> {
    let db = &state.db;
    let mut result = Ok(());
    let mut pending = db
        .collection::<Pending>(COLLECTION)
        .find(doc! {"kind":GATE,"pending_at":window})
        .sort(doc! {"pending_at":1})
        .limit(BATCH)
        .await?;
    while let Some(p) = pending.try_next().await? {
        match Box::pin(resume(state, dir, posts, &p)).await {
            Ok(()) => {
                db.collection::<Document>(COLLECTION).update_one(
                    doc!{"_id":key(&format!("chat:{}:{}",p.user_id,p.workspace)),"occurrence":&p.occurrence},
                    doc!{"$unset":{"pending_at":1,"destination":1,"rows":1,"home":1,"agent":1,"occurrence":1}}
                ).await?;
            }
            Err(e) => result = Err(e),
        }
    }
    result
}
