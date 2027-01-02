//! A person answers in one private chat. The model can only offer a draft.
//! The sealed bytes and decision, not a matching phrase or a mode, authorize sending.
use super::*;
#[cfg(test)]
mod tests;
use crate::{
    models::{
        assistant_conversation::ChannelOrigin,
        guild_link::Destination,
        workspace_proposal::{COLLECTION_NAME, Proposal},
    },
    services::{
        assistant_continuation::canonical_digest,
        assistant_team_service as team,
        assistant_workspaces::{
            self as workspaces,
            operations::{self, delegated},
        },
        erasure_admission, guild, transaction_service,
    },
};
use guild_client::AnswerToConfirm;
use guild_client::contract::{
    ask::{Answer, AnswerAsk, Ask, AskBody, AskState, Choice, Verdict},
    common::{Party, Revision},
    ids::{AskId, MemberId, WorkItemId, WorkspaceId},
};
use serde::{Deserialize, Serialize};

mod draft;
pub(crate) use draft::prepare;
mod send;
pub(crate) use send::{Details, confirmed};
pub(crate) const PURPOSE: &str = "guild_answer";
const PREFIX: &str = "answer-";
const DECISION_LIFETIME: chrono::Duration = chrono::Duration::minutes(10);

pub(crate) fn enabled(state: &AppState) -> bool {
    state
        .workspaces
        .as_ref()
        .is_some_and(|cfg| cfg.answer_client.is_some())
}
fn deployment(state: &AppState) -> Result<String> {
    let cfg = state.workspaces.as_ref().ok_or(Error::Refused)?;
    let client = cfg.answer_client.as_deref().ok_or(Error::Refused)?;
    Ok(canonical_digest(&json!([cfg.base, client])))
}

// The switch is authoritative even on a fleet with the same draft version
// on both sides of the confirmation change. Older contracts get a page link.
pub(crate) async fn supported(state: &AppState) -> bool {
    if !enabled(state) {
        return false;
    }
    let Ok(call) = operations::call(state, "getReadiness", None, None) else {
        return false;
    };
    let Ok(reply) = call
        .request
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await
    else {
        return false;
    };
    if !reply.status().is_success() {
        return false;
    }
    let Some(version) = reply
        .headers()
        .get("x-guild-version")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split_ascii_whitespace().next())
    else {
        return false;
    };
    let Some(rest) = version.strip_prefix("1.") else {
        return false;
    };
    if let Some(draft) = rest.strip_prefix("0.0-draft.") {
        return draft.parse::<u32>().is_ok_and(|n| n >= 10);
    }
    rest.split_once('.')
        .is_some_and(|(minor, patch)| minor.parse::<u32>().is_ok() && patch.parse::<u32>().is_ok())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Offer {
    deployment: String,
    agent: String,
    channel: Option<Destination>,
    workspace: WorkspaceId,
    member: MemberId,
    ask: AskId,
    #[serde(default)]
    item: Option<WorkItemId>,
    revision: Revision,
    // Only pending closed notices carry this field. Older readers deny
    // unknown fields and cannot approve unchecked text for these notices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    closed_choices: Option<Vec<String>>,
    // A question notice begins with neither a draft nor an answer.
    draft: Option<String>,
    body: Option<String>,
    decision: Option<Decision>,
}
#[derive(Serialize, Deserialize)]
struct Decision {
    by: String,
    id: String,
    // Keep the same matching rules on retries. Older replicas can still
    // introspect a confirmed answer and require byte-identical resubmission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    closed_choices: Option<Vec<String>>,
}

fn routed(thread: &AssistantConversation) -> bool {
    thread.guild_run_id.is_some() || thread.report_to.is_some() || !thread.deliver_also.is_empty()
}

impl Offer {
    async fn seal(&self, state: &AppState, row: &mut Proposal) -> Result<()> {
        let payload = serde_json::to_value(self).map_err(|_| Error::Invalid)?;
        store::bind_intent(row, &payload);
        store::seal(state, row, &payload).await
    }
    async fn open(state: &AppState, row: &Proposal) -> Result<Self> {
        if row.expires_at <= Utc::now() {
            return Err(Error::Missing);
        }
        Self::read(state, row).await
    }

    // An expired record can still identify the question for a link.
    async fn read(state: &AppState, row: &Proposal) -> Result<Self> {
        let payload = store::open_intent(state, row).await?;
        let offer: Self = serde_json::from_value(payload).map_err(|_| Error::Refused)?;
        if !row.proposal_id.starts_with(PREFIX)
            || !row.id.starts_with(PREFIX)
            || row.phase != "proposal"
            || row.generation != 1
            || row.approved_at.is_some() != offer.decision.is_some()
        {
            return Err(Error::Refused);
        }
        Ok(offer)
    }
    fn question_path(&self) -> String {
        match &self.item {
            Some(item) => guild::requester::answer_url("", &self.workspace, item, &self.ask),
            None => format!("/assistant/workspaces?workspace={}", self.workspace),
        }
    }

    async fn live(&self, state: &AppState, row: &Proposal) -> Result<AssistantConversation> {
        let db = &state.db;
        let thread = db
            .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
            .find_one(doc! {
                "_id": &row.conversation_id, "user_id": &row.user_id, "agent_id": &self.agent,
            })
            .await?
            .ok_or(Error::Refused)?;
        self.check_thread(state, &thread).await?;
        Ok(thread)
    }

    async fn check_thread(&self, state: &AppState, thread: &AssistantConversation) -> Result<()> {
        let db = &state.db;
        if thread.agent_id.as_deref() != Some(&self.agent)
            || routed(thread)
            || !delegated::active(db, &thread.user_id).await?
            || (!thread.is_subagent()
                && self.channel.is_none()
                && self.draft.is_some()
                && !super::enabled(db, &thread.user_id).await?)
            || !guild::requester::answer_chat(db, thread, self.channel.as_ref()).await?
        {
            return Err(Error::Refused);
        }
        let mut expected = deployment(state)?;
        if thread.is_subagent() {
            let binding = Box::pin(guild::requester::goals::coordinator::answer_binding(
                state,
                thread,
                self.workspace.as_str(),
                self.member.as_str(),
            ))
            .await
            .map_err(|_| Error::Refused)?;
            expected = canonical_digest(&json!([expected, binding]));
        }
        if self.deployment != expected {
            return Err(Error::Refused);
        }
        Ok(())
    }
}

fn start(mut row: Proposal, draft: bool) -> Proposal {
    let prefix = if draft { "D" } else { "Q" };
    let code = format!("{prefix}{}", &Uuid::new_v4().simple().to_string()[..10]);
    row.id = format!("{PREFIX}{}", row.id);
    row.proposal_id = format!("{PREFIX}{code}");
    row.phase = "proposal".into();
    row.generation = 1;
    row.expires_at = row.created_at
        + if draft {
            DECISION_LIFETIME
        } else {
            chrono::Duration::days(7)
        };
    row
}
pub(crate) fn code(row: &Proposal) -> &str {
    row.proposal_id.strip_prefix(PREFIX).unwrap_or_default()
}
fn bytes(answer: Answer) -> Result<String> {
    serde_json::to_string(&AnswerAsk {
        answer,
        usage: None,
    })
    .map_err(|_| Error::Invalid)
}

async fn insert(state: &AppState, row: &Proposal) -> Result<()> {
    let db = &state.db;
    transaction_service::run_db_only(db, &(db, row), |tx, &(db, row)| {
        Box::pin(async move {
            erasure_admission::fence_in_session(db, &row.user_id, tx).await?;
            db.collection::<Proposal>(COLLECTION_NAME)
                .insert_one(row)
                .session(&mut *tx)
                .await?;
            Ok(())
        })
    })
    .await?;
    Ok(())
}

pub(crate) enum Reply<'a> {
    Typed(&'a str),
    Approve,
}
impl Reply<'_> {
    fn valid_code(&self, id: &str) -> bool {
        let prefix = match self {
            Self::Approve => "D",
            Self::Typed(_) => "Q",
        };
        id.len() == 11
            && id
                .get(..1)
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
            && id[1..].bytes().all(|b| b.is_ascii_hexdigit())
    }
}

pub(crate) fn parse(text: &str) -> Option<(&str, Reply<'_>)> {
    let (id, reply) = if text
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case("yes "))
    {
        (text[4..].trim_end_matches(' '), Reply::Approve)
    } else {
        let (id, rest) = text.split_once([' ', '\n', ':', ','])?;
        (id, Reply::Typed(rest))
    };
    reply.valid_code(id).then_some((id, reply))
}

#[cfg_attr(test, derive(Debug, PartialEq))]
pub(crate) enum Receipt {
    Answer(&'static str),
    Choose(String),
    Expired(String),
}

fn match_choice<'a>(choices: &'a [String], reply: &str) -> Option<&'a str> {
    // Prefer an exact answer. Notices display inner curly quotes as straight
    // quotes. Accept that spelling only if it identifies one original choice.
    if let Some(exact) = choices.iter().find(|s| *s == reply) {
        return Some(exact);
    }
    let key = |s: &str| s.trim().replace(['“', '”'], "\"").to_lowercase();
    let reply_key = key(reply);
    let mut matches = choices.iter().filter(|s| key(s) == reply_key);
    let choice = matches.next()?;
    matches.next().is_none().then_some(choice)
}

async fn choose_again(
    db: &Database,
    origin: Option<&ChannelOrigin>,
    choices: &[String],
) -> Result<Receipt> {
    // Web events are translated when the transcript is displayed.
    let language = match origin {
        Some(origin) => crate::services::channel_notices::chat_language(
            db,
            &origin.nyxbot_channel_id,
            &origin.partition,
        )
        .await?
        .unwrap_or_default(),
        None => crate::models::nyxbot_channel::NoticeLanguage::English,
    };
    Ok(Receipt::Choose(guild::requester::choice_prompt(
        choices, language,
    )))
}

pub(crate) async fn receive(
    state: &AppState,
    owner: &str,
    conversation: &str,
    origin: Option<&ChannelOrigin>,
    id: &str,
    reply: Reply<'_>,
) -> Result<Receipt> {
    if !reply.valid_code(id) {
        return Err(Error::Invalid);
    }
    let mut id = id.to_ascii_lowercase();
    id[..1].make_ascii_uppercase();
    let rows = state.db.collection::<Proposal>(COLLECTION_NAME);
    let mut row = rows
        .find_one(doc! {
            "proposal_id":format!("{PREFIX}{id}"),"user_id":owner,"conversation_id":conversation,
            "phase":"proposal","generation":1_i64
        })
        .await?
        .ok_or(Error::Missing)?;
    let mut offer = Offer::read(state, &row).await?;
    match (origin, &offer.channel) {
        (None, None) => {}
        (Some(a), Some(b))
            if a.nyxbot_channel_id == b.origin.nyxbot_channel_id
                && a.partition == b.origin.partition
                && a.platform == b.origin.platform
                && a.thread.is_none()
                && a.org_execution.is_none() => {}
        _ => return Err(Error::Refused),
    }
    offer.live(state, &row).await?;
    if row.expires_at <= Utc::now() {
        return Ok(Receipt::Expired(offer.question_path()));
    }
    let body = match (reply, offer.draft.as_ref()) {
        (Reply::Approve, Some(_)) => offer.body.clone().ok_or(Error::Changed)?,
        (Reply::Typed(s), None) if s.chars().count() <= 20_000 => {
            let choices = offer
                .closed_choices
                .as_deref()
                .or_else(|| offer.decision.as_ref()?.closed_choices.as_deref());
            let text = if let Some(choices) = choices {
                let Some(choice) = match_choice(choices, s) else {
                    if offer.decision.is_some() {
                        return Err(Error::Changed);
                    }
                    return choose_again(&state.db, origin, choices).await;
                };
                choice
            } else {
                s
            };
            if text.trim().is_empty() || text.chars().count() > 20_000 || team::looks_secret(text) {
                return Err(Error::Invalid);
            }
            bytes(Answer::Question {
                note: None,
                text: text.to_owned(),
            })?
        }
        _ => return Err(Error::Invalid),
    };
    if row.approved_at.is_none() {
        let digest = row.digest.clone();
        offer.body = Some(body);
        offer.decision = Some(Decision {
            by: "user".into(),
            id: row.id.clone(),
            closed_choices: offer.closed_choices.take(),
        });
        let approved_at = bson::DateTime::now();
        row.approved_at = Some(approved_at.to_chrono());
        row.expires_at = row
            .expires_at
            .min(approved_at.to_chrono() + DECISION_LIFETIME);
        offer.seal(state, &mut row).await?;
        // One owner action wins, across replicas. No model or ordinary
        // acknowledgement write can create the sealed decision.
        let changed = rows
            .update_one(
                doc! {"_id":&row.id,"user_id":owner,"conversation_id":conversation,"digest":digest,
                "approved_at":null,"expires_at":{"$gt":bson::DateTime::now()}},
                doc!{"$set":{
                    "approved_at":approved_at,"expires_at":bson::DateTime::from_chrono(row.expires_at),
                    "sealed":row.sealed.clone().ok_or(Error::Invalid)?,"digest":&row.digest
                }},
            )
            .await?;
        if changed.matched_count != 1 {
            if row.expires_at <= Utc::now() {
                return Ok(Receipt::Expired(offer.question_path()));
            }
            return Err(Error::Changed);
        }
    } else if offer.body.as_ref() != Some(&body) {
        return Err(Error::Changed);
    }
    Box::pin(send::submit(state, &row, &offer))
        .await
        .map(Receipt::Answer)
}

// The requester has already verified the live work, root and recipient.
// This value is inserted in the same transaction as the notice and receipt.
pub(crate) async fn question(
    state: &AppState,
    link: &crate::models::guild_link::Link,
    ask: &Ask,
    binding: Option<String>,
) -> Result<Proposal> {
    let member = MemberId::try_from(link.member_id.clone()).map_err(|_| Error::Invalid)?;
    let AskBody::Question {
        choices, closed, ..
    } = &ask.body
    else {
        return Err(Error::Refused);
    };
    if !link.owner_kind.is_person()
        || link.parent.is_some()
        || link.communication.is_some()
        || ask.state != AskState::Open
        || ask.to != Party::Member(member.clone())
        || (*closed && choices.is_empty())
        || !supported(state).await
    {
        return Err(Error::Refused);
    }
    let mut row = start(
        store::initial_for(&link.user_id, &link.conversation_id, &link.turn_id)?,
        false,
    );
    let mut deployment = deployment(state)?;
    if let Some(binding) = binding {
        deployment = canonical_digest(&json!([deployment, binding]));
    }
    let offer = Offer {
        deployment,
        agent: link.agent_id.clone(),
        channel: link.destination.clone(),
        workspace: WorkspaceId::try_from(link.workspace_id.clone()).map_err(|_| Error::Invalid)?,
        member,
        ask: ask.id.clone(),
        item: ask.work_item_id.clone(),
        revision: ask.revision,
        closed_choices: closed.then(|| choices.clone()),
        draft: None,
        body: None,
        decision: None,
    };
    offer.live(state, &row).await?;
    offer.seal(state, &mut row).await?;
    Ok(row)
}

pub(crate) async fn cards(state: &AppState, thread: &AssistantConversation) -> Result<Vec<Value>> {
    let mut cards = vec![];
    if enabled(state) {
        let mut rows = state
            .db
            .collection::<Proposal>(COLLECTION_NAME)
            .find(doc! {
                "user_id": &thread.user_id, "conversation_id": &thread.id, "phase": "proposal",
                "proposal_id": {"$regex": "^answer-D"},
                "expires_at": {"$gt": bson::DateTime::now()}
            })
            .sort(doc! {"created_at": -1})
            .limit(8)
            .await?;
        while let Some(row) = rows.try_next().await? {
            let Ok(offer) = Offer::open(state, &row).await else {
                continue;
            };
            if offer.channel.is_none()
                && offer.check_thread(state, thread).await.is_ok()
                && let Some(display) = &offer.draft
            {
                cards.push(json!({
                    "code": code(&row), "text": display, "expires_at": row.expires_at,
                    "confirmed": row.approved_at.is_some(), "question_path":offer.question_path()
                }));
            }
        }
    }
    Ok(cards)
}

pub(crate) async fn button(
    state: &AppState,
    person: Person,
    conversation: &str,
    id: &str,
) -> Result<Value> {
    person.revalidate(state).await?;
    let Receipt::Answer(status) = receive(
        state,
        &person.user.to_string(),
        conversation,
        None,
        id,
        Reply::Approve,
    )
    .await?
    else {
        return Err(Error::Reason(reqwest::StatusCode::GONE, "expired"));
    };
    if status == send::PERSON_REQUIRED {
        return Ok(json!({"outcome":"refused","reason":"person_required"}));
    }
    Ok(json!({"outcome": match status {
        send::SENT=>"sent", send::SETTLED=>"settled", send::CHANGED=>"changed", _=>"refused"
    }}))
}

pub(crate) async fn remember(
    state: &AppState,
    origin: &ChannelOrigin,
    receipt: Option<&str>,
    platform_id: Option<String>,
) {
    let (Some(id), Some(platform_id)) = (
        receipt.filter(|r| r.starts_with(PREFIX)),
        platform_id.filter(|i| !i.is_empty()),
    ) else {
        return;
    };
    let anchor = canonical_digest(&json!([
        origin.nyxbot_channel_id,
        origin.partition,
        platform_id
    ]));
    let _ = state
        .db
        .collection::<Document>(COLLECTION_NAME)
        .update_one(
            doc! {
                "_id": id, "proposal_id": {"$regex": "^answer-Q"},
                "answer_anchor": null, "approved_at": null
            },
            doc! {"$set": {"answer_anchor": anchor}},
        )
        .await;
}

pub(crate) async fn replied_to(
    state: &AppState,
    owner: &str,
    conversation: &str,
    origin: &ChannelOrigin,
    platform_id: &str,
) -> AppResult<Option<String>> {
    let anchor = canonical_digest(&json!([
        origin.nyxbot_channel_id,
        origin.partition,
        platform_id
    ]));
    let row = state
        .db
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one(doc! {
            "user_id": owner, "conversation_id": conversation,
            "phase": "proposal", "answer_anchor": anchor
        })
        .await?;
    Ok(row.map(|row| code(&row).to_owned()))
}

pub(crate) fn outcome(state: &AppState, result: Result<Receipt>) -> String {
    let frontend = state.config.frontend_url.trim_end_matches('/');
    match result {
        Ok(Receipt::Answer(message)) => message,
        Ok(Receipt::Choose(message)) => return message,
        Ok(Receipt::Expired(path)) => return format!("This code expired, so open the question in Workspaces at {frontend}{path}"),
        Err(Error::Missing) => return format!("This code is no longer available, so open Workspaces at {frontend}/assistant/workspaces"),
        Err(Error::Unavailable | Error::Busy | Error::RetryAfter(..)) => {
            "Sending could not be confirmed. Try the same answer again before the code expires."
        }
        Err(Error::Invalid) => "This answer cannot be sent. Open the question in Workspaces.",
        Err(_) => {
            "This confirmation is expired, changed or unavailable. Check the current question in Workspaces."
        }
    }.to_owned()
}

// Browser messages with an explicit code never enter model admission, even
// when the decision expired. History stores only the server's outcome.
pub(crate) async fn web(
    state: &AppState,
    person: Person,
    conversation: &str,
    id: &str,
    reply: Reply<'_>,
) -> AppResult<String> {
    person.admit(state).await?;
    person.revalidate(state).await?;
    let owner = person.user.to_string();
    let db = &state.db;
    assistant_nyxagent::require_public_conversation(conversation)?;
    let thread = assistant_nyxagent::load_owned_thread(db, &owner, conversation).await?;
    if thread
        .active_turn
        .as_ref()
        .is_some_and(|turn| turn.guild.is_some())
        || !guild::requester::answer_chat(db, &thread, None).await?
        || (thread.guild_run_id.is_none()
            && assistant_nyxagent::authorize_thread_read(db, &thread)
                .await?
                .is_some())
    {
        return Err(workspaces::refused());
    }
    let result = if routed(&thread) {
        if thread.is_subagent() {
            return Err(workspaces::refused());
        }
        Err(Error::Refused)
    } else {
        Box::pin(receive(state, &owner, conversation, None, id, reply)).await
    };
    let status = outcome(state, result);
    let turn = Uuid::new_v4().to_string();
    let args = (
        db,
        person,
        owner.as_str(),
        conversation,
        turn.as_str(),
        status.as_str(),
        thread.guild_run_id.as_deref(),
    );
    transaction_service::run_db_only(db, &args, |tx, &(db, person, owner, conversation, turn, status, run)| {
        Box::pin(async move {
            store::recheck(tx, db, owner, Actor::Human(person)).await?;
            let row = db.collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
                .find_one_and_update(
                    doc! {"_id":conversation,"user_id":owner,"group_id":null,"guild_run_id":run,"active_turn.guild":null,"automation_thread":{"$ne":true}},
                    doc! {"$inc":{"message_count":1_i64},"$currentDate":{"updated_at":true}},
                )
                .session(&mut *tx)
                .await?
                .ok_or_else(workspaces::refused)?;
            db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME)
                .insert_one(doc! {
                    "_id":Uuid::new_v4().to_string(),"user_id":owner,"conversation_id":conversation,
                    "turn_id":turn,"seq":row.message_count+1,"role":"event","text":status,"status":"completed",
                    "created_at":bson::DateTime::now(),"origin":"event","activities":[],"attachments":[],"activity_total":0_i64
                })
                .session(&mut *tx)
                .await?;
            Ok(())
        })
    }).await?;
    Ok(turn)
}
