//! The unique personal deletion receipt owns the optional workspace row.
//! Older workers only update their own fields. A completed row is removed
//! after 90 days, leaving the receipt's checked marker in place.
use super::*;
use crate::services::{
    coordination_service::{LeaseStore, cluster_lease_runtime},
    transaction_service,
};
use futures::TryStreamExt;
use mongodb::{Collection, Database};

fn jobs(db: &Database) -> Collection<Document> {
    transaction_service::durable_database(db).collection(JOBS)
}

pub(super) fn open(
    receipt: &mut Document,
    at: DateTime<Utc>,
    plan: &Plan,
) -> crate::errors::AppResult<()> {
    let choices = bson::to_bson(&plan.choices)
        .map_err(|_| crate::errors::AppError::Internal("Invalid workspace decision".into()))?;
    receipt.insert("workspace_checked", true);
    receipt.insert(
        "workspace_cleanup",
        doc! {
            "deadline":bson::DateTime::from_chrono(at+chrono::Duration::days(30)),
            "state":if plan.partial {"check_needed"}else{"open"},
            "choices":choices,"pending":[],"version":1_i64
        },
    );
    Ok(())
}

pub(crate) async fn purge(db: &Database) -> crate::errors::AppResult<()> {
    let rows = jobs(db);
    let expired = doc! {"workspace_cleanup.purge_after":{"$lte":bson::DateTime::now()}};
    let ids = rows
        .find(expired.clone())
        .projection(doc! {"_id":1})
        .limit(100)
        .await?
        .try_collect::<Vec<_>>()
        .await?;
    if !ids.is_empty() {
        let mut filter = expired;
        filter.insert(
            "_id",
            doc! {"$in":ids.iter().filter_map(|d|d.get("_id")).cloned().collect::<Vec<_>>()},
        );
        rows.update_many(filter, doc! {"$unset":{"workspace_cleanup":""}})
            .await?;
    }
    Ok(())
}

#[derive(Deserialize, Serialize, Clone)]
struct Pending {
    workspace: WorkspaceId,
    member: MemberId,
    key: String,
    new_owner: Option<String>,
    whole: bool,
    id: Option<ErasureId>,
}

#[derive(Deserialize)]
struct Row {
    #[serde(rename = "_id")]
    id: String,
    user_id: String,
    workspace_cleanup: Cleanup,
}

#[derive(Deserialize)]
struct Cleanup {
    deadline: bson::DateTime,
    state: String,
    choices: Vec<Decision>,
    pending: Vec<Pending>,
    version: i64,
    #[serde(default)]
    seen_open: bool,
    #[serde(default)]
    seen_due: bool,
}

fn row(d: Document) -> Result<Row> {
    bson::from_document(d).map_err(|_| Error::Unavailable)
}

fn unchecked() -> Document {
    doc! {"workspace_checked":null,"workspace_cleanup":{"$exists":false},"user_id":{"$type":"string","$ne":""}}
}
fn oldest() -> Document {
    doc! {"accepted_at":1,"_id":1}
}
fn missing(state: &AppState) -> Value {
    let role = state
        .workspaces
        .as_ref()
        .and_then(|c| c.operator_role.as_deref())
        .unwrap_or("");
    json!({"items":[],"partial":true,"missing_role":role})
}

pub(crate) async fn list(state: &AppState, after: Option<String>) -> Result<Value> {
    let rows = jobs(&state.db);
    let mut filter = doc! {"workspace_cleanup.state":{"$in":["open","check_needed"]}};
    if let Some(id) = after {
        if Uuid::parse_str(&id).is_err() {
            return Err(Error::Invalid);
        }
        filter.insert("_id", doc! {"$gt":id});
    }
    let entries = rows
        .find(filter)
        .sort(doc! {"_id":1})
        .limit(26)
        .await?
        .try_collect::<Vec<_>>()
        .await?;
    let more = entries.len() > 25;
    let now = Utc::now();
    let due = now + chrono::Duration::days(7);
    let mut items = vec![];
    for d in entries.into_iter().take(25) {
        let r = row(d)?;
        let c = r.workspace_cleanup;
        items.push(json!({"id":r.id,"subject":r.user_id,"deadline":c.deadline.timestamp_millis(),"state":c.state,
            "notice_open":!c.seen_open,"notice_due":!c.seen_due && c.deadline.to_chrono()<=due,
            "choices":c.choices,"waiting":!c.pending.is_empty()}));
    }
    let count = rows.count_documents(unchecked()).await?;
    let lost = rows
        .count_documents(
            doc! {"workspace_checked":null,"workspace_cleanup":{"$exists":false},
            "$or":[{"user_id":{"$not":{"$type":"string"}}},{"user_id":""}]},
        )
        .await?;
    let first = rows
        .find_one(unchecked())
        .sort(oldest())
        .projection(doc! {"accepted_at":1,"workspace_seen_unchecked":1})
        .await?;
    let at = first
        .as_ref()
        .and_then(|d| d.get_datetime("accepted_at").ok().copied())
        .map(|at| at.timestamp_millis());
    let notice = first
        .filter(|d| {
            d.get_bool("workspace_seen_unchecked") != Ok(true)
                && at.is_some_and(|a| a <= (now - chrono::Duration::days(23)).timestamp_millis())
        })
        .and_then(|d| d.get_str("_id").ok().map(str::to_owned));
    Ok(
        json!({"items":items,"now":now.timestamp_millis(),"notice_unchecked":notice,"more":more,"unchecked":count,"cannot_check":lost,"oldest":at}),
    )
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Request {
    Preview {
        subject: Uuid,
    },
    Check,
    Acknowledge {
        id: Uuid,
        notice: Notice,
    },
    Continue {
        id: Uuid,
    },
    Erase {
        id: Uuid,
        #[serde(default)]
        owners: std::collections::BTreeMap<MemberId, Uuid>,
        #[serde(default)]
        whole: Vec<MemberId>,
    },
}

// These are shared, durable in-app notices. GET and repeated page visits
// never consume them. Acknowledgment is idempotent across administrators.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Notice {
    Opened,
    Due,
    Unchecked,
}

async fn acknowledge(db: &Database, id: Uuid, notice: Notice) -> Result<Value> {
    let mut filter = doc! {"workspace_cleanup.state":{"$in":["open","check_needed"]}};
    let field = match notice {
        Notice::Opened => "workspace_cleanup.seen_open",
        Notice::Due => {
            filter.insert(
                "workspace_cleanup.deadline",
                doc! {"$lte":bson::DateTime::from_chrono(Utc::now()+chrono::Duration::days(7))},
            );
            "workspace_cleanup.seen_due"
        }
        Notice::Unchecked => {
            filter = unchecked();
            filter.insert(
                "accepted_at",
                doc! {"$lte":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::days(23))},
            );
            "workspace_seen_unchecked"
        }
    };
    filter.insert("_id", id.to_string());
    jobs(db)
        .update_one(filter, doc! {"$set":{field:true}})
        .await?;
    Ok(json!({"ok":true}))
}

enum Progress {
    Done,
    Running,
    Refused,
}

// Progress is the checked bit on each existing receipt. Save after each
// complete search, including an empty one. A crash leaves the rest pending.
async fn check(state: &AppState, person: Person) -> Result<Value> {
    let rows = jobs(&state.db);
    let batch = rows
        .find(unchecked())
        .sort(oldest())
        .projection(doc! {"user_id":1,"accepted_at":1})
        .limit(8)
        .await?
        .try_collect::<Vec<_>>()
        .await?;
    let mut checked = 0;
    for d in batch {
        let user = d.get_str("user_id").map_err(|_| Error::Changed)?;
        let at = d
            .get_datetime("accepted_at")
            .map_err(|_| Error::Changed)?
            .to_chrono();
        let records = records(state, person, user).await?;
        let mut changes = doc! {"workspace_checked":true};
        if !records.is_empty() {
            open(&mut changes, at, &Plan::default())?
        }
        let mut filter = unchecked();
        filter.insert("_id", d.get("_id").cloned().ok_or(Error::Changed)?);
        filter.insert("user_id", user);
        checked += rows
            .update_one(
                filter,
                doc! {"$set":changes,"$unset":{"workspace_seen_unchecked":""}},
            )
            .await?
            .modified_count;
    }
    Ok(json!({"checked":checked}))
}

impl Row {
    // Persist member IDs and a stable request key BEFORE createErasure. A
    // running erasure can disappear from findPersonRecords before its reply.
    async fn save(&mut self, db: &Database, close: bool) -> Result<()> {
        let c = &mut self.workspace_cleanup;
        let pending = bson::to_bson(&c.pending).map_err(|_| Error::Unavailable)?;
        let mut fields = doc! {"workspace_cleanup.pending":pending,"workspace_cleanup.state":if close {"closed"} else {"open"}};
        if close {
            fields.insert(
                "workspace_cleanup.purge_after",
                bson::DateTime::from_chrono(Utc::now() + chrono::Duration::days(90)),
            );
        }
        let changed = jobs(db)
            .update_one(
                doc! {"_id":&self.id,"user_id":&self.user_id,"workspace_cleanup.version":c.version,
                "workspace_cleanup.state":{"$in":["open","check_needed"]}},
                doc! {"$set":fields,"$inc":{"workspace_cleanup.version":1_i64}},
            )
            .await?;
        if changed.modified_count != 1 {
            return Err(Error::Changed);
        }
        c.version += 1;
        Ok(())
    }

    async fn advance(
        &mut self,
        state: &AppState,
        person: Person,
        index: usize,
    ) -> Result<Progress> {
        let mut entry = self.workspace_cleanup.pending[index].clone();
        let verify = |answer: &Erasure| {
            answer.workspace_id == entry.workspace
                && answer.member_id.as_ref() == Some(&entry.member)
                && answer.erase_workspace == entry.whole
                && !answer.erase_text
        };
        if entry.id.is_none() {
            let body = CreateErasure {
                workspace_id: entry.workspace.clone(),
                member: entry.member.to_string(),
                erase_text: false,
                erase_workspace: entry.whole,
                new_owner: entry.new_owner.clone(),
            };
            let answer: Erasure =
                match send(state, person, Operation::Create(&body, &entry.key)).await {
                    Ok(a) => a,
                    Err(Error::Invalid | Error::Reason(_, "invalid_state") | Error::Conflict) => {
                        // A definite refusal permits a new reviewed decision.
                        self.workspace_cleanup.pending.remove(index);
                        self.save(&state.db, false).await?;
                        return Ok(Progress::Refused);
                    }
                    Err(e) => return Err(e),
                };
            if !verify(&answer) {
                return Err(Error::Changed);
            }
            entry.id = Some(answer.id);
            self.workspace_cleanup.pending[index] = entry.clone();
            self.save(&state.db, false).await?;
        }
        let id = entry.id.as_ref().ok_or(Error::Unavailable)?;
        for round in 0..3 {
            let status: Erasure = send(state, person, Operation::Status(id)).await?;
            if status.id != *id || !verify(&status) {
                return Err(Error::Changed);
            }
            if status.state == ErasureState::Done {
                self.workspace_cleanup.pending.remove(index);
                self.save(&state.db, false).await?;
                return Ok(Progress::Done);
            }
            if round < 2 {
                tokio::time::sleep(Duration::from_millis(350)).await;
            }
        }
        Ok(Progress::Running)
    }
}

async fn erase(
    state: &AppState,
    person: Person,
    id: Uuid,
    owners: std::collections::BTreeMap<MemberId, Uuid>,
    whole: Vec<MemberId>,
    resume: bool,
) -> Result<Value> {
    let db = &state.db;
    let mut r = row(jobs(db)
        .find_one(
            doc! {"_id":id.to_string(),"workspace_cleanup.state":{"$in":["open","check_needed"]}},
        )
        .await?
        .ok_or(Error::Missing)?)?;
    if owners.len() > 1000 || whole.len() > 1000 {
        return Err(Error::Invalid);
    }
    let mut remaining = 8;
    let mut refused = false;
    for index in (0..r.workspace_cleanup.pending.len()).rev().take(remaining) {
        refused |= matches!(r.advance(state, person, index).await?, Progress::Refused);
        remaining -= 1;
    }
    let found = records(state, person, &r.user_id).await?;
    for record in &found {
        if remaining == 0 || refused || resume {
            break;
        }
        if r.workspace_cleanup
            .pending
            .iter()
            .any(|p| p.member == record.member_id)
        {
            continue;
        }
        let choice = r.workspace_cleanup.choices.iter().find(|d| {
            d.member == record.member_id && d.workspace == record.workspace_id && d.confirmed
        });
        let mut heir = None;
        let mut all = false;
        match record.needs {
            Some(ErasureNeed::Removal | ErasureNeed::Unknown) => continue,
            Some(ErasureNeed::WholeWorkspace) => {
                // No implicit destruction for a newly discovered workspace.
                if !whole.contains(&record.member_id)
                    && !choice.is_some_and(|d| d.choice == Choice::Erase)
                {
                    continue;
                }
                all = true;
            }
            Some(ErasureNeed::NewOwner) => {
                heir = owners
                    .get(&record.member_id)
                    .map(|u| u.to_string())
                    .or_else(|| {
                        choice
                            .and_then(|d| d.new_owner.as_ref())
                            .map(|who| match who {
                                Nominee::Account(u) => u.to_string(),
                                Nominee::Member(m) => m.to_string(),
                            })
                    });
                if heir.is_none() {
                    continue;
                }
            }
            None if record.active => continue,
            None => (),
        }
        let index = r.workspace_cleanup.pending.len();
        r.workspace_cleanup.pending.push(Pending {
            workspace: record.workspace_id.clone(),
            member: record.member_id.clone(),
            key: Uuid::new_v4().to_string(),
            whole: all,
            new_owner: heir,
            id: None,
        });
        r.save(db, false).await?;
        refused |= matches!(r.advance(state, person, index).await?, Progress::Refused);
        remaining -= 1;
    }
    let left = records(state, person, &r.user_id).await?;
    let waiting = !r.workspace_cleanup.pending.is_empty();
    let closed = left.is_empty() && !waiting && !refused;
    r.save(db, closed).await?;
    Ok(json!({"items":left,"closed":closed,"waiting":waiting,"refused":refused,"partial":false}))
}

pub(crate) async fn admin(state: &AppState, person: Person, req: Request) -> Result<Value> {
    if let Request::Acknowledge { id, notice } = req {
        return acknowledge(&state.db, id, notice).await;
    }
    if operator_role(state, person).await?.is_none() {
        return Ok(missing(state));
    }
    let name = match &req {
        Request::Preview { subject } => {
            return match tokio::time::timeout(
                Duration::from_secs(8),
                Box::pin(records(state, person, &subject.to_string())),
            )
            .await
            {
                Ok(Ok(rows)) => Ok(json!({"items":rows,"partial":false})),
                Ok(Err(Error::Refused)) => Ok(missing(state)),
                _ => Ok(json!({"items":[],"partial":true,"unavailable":true})),
            };
        }
        Request::Check => "workspace-erasure-check".to_string(),
        Request::Acknowledge { .. } => return Err(Error::Invalid),
        Request::Continue { id } | Request::Erase { id, .. } => format!("workspace-erasure-{id}"),
    };
    let runtime = cluster_lease_runtime();
    let lease = runtime
        .acquire(&state.db, &name)
        .await?
        .ok_or(Error::Busy)?;
    let work = async {
        match req {
            Request::Check => Box::pin(check(state, person)).await,
            Request::Erase { id, owners, whole } => {
                Box::pin(erase(state, person, id, owners, whole, false)).await
            }
            Request::Continue { id } => {
                Box::pin(erase(state, person, id, Default::default(), vec![], true)).await
            }
            _ => Err(Error::Invalid),
        }
    };
    let result = runtime
        .run_while_renewed(
            &state.db,
            &lease,
            tokio::time::timeout(Duration::from_secs(18), Box::pin(work)),
        )
        .await;
    let _ = LeaseStore::release(&state.db, &lease).await;
    match result {
        Some(Ok(Err(Error::Refused))) => Ok(missing(state)),
        Some(Ok(result)) => result,
        _ => Err(Error::Unavailable),
    }
}
