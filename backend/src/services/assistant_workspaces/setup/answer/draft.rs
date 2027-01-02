//! Build the text for the person from the same typed answer we serialize.
//! The model never supplies a summary or a confirmation code.
use super::*;
use crate::models::{assistant_message, nyxbot_channel::NoticeLanguage as Language};
use guild::requester::goals::inbox;
use guild_client::contract::{
    ask::StopReason,
    common::{Actor as Sender, Assignee, Used},
    ids::AgentId,
};
use operations::needs::stop;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    workspace_id: WorkspaceId,
    ask_id: AskId,
    revision: Option<Revision>,
    kind: String,
    text: Option<String>,
    choice: Option<Choice>,
    verdict: Option<Verdict>,
    agent_id: Option<AgentId>,
}

impl Request {
    fn answer(self, ask: &AskBody) -> Result<Answer> {
        let note = self.text.unwrap_or_default();
        let target = self.agent_id.map(Assignee::Agent);
        let n = note.chars().count();
        match (self.kind.as_str(), ask, self.verdict, self.choice, target) {
            (
                "question",
                AskBody::Question {
                    closed, choices, ..
                },
                None,
                None,
                None,
            ) if !note.trim().is_empty() && n <= 20000 && (!closed || choices.contains(&note)) => {
                Ok(Answer::Question {
                    text: note,
                    note: None,
                })
            }
            ("review", AskBody::Review { .. }, Some(verdict), None, None)
                if n <= 20000
                    && (verdict == Verdict::Approve
                        || (verdict == Verdict::RequestChanges && !note.trim().is_empty())) =>
            {
                Ok(Answer::Review {
                    verdict,
                    feedback: note,
                })
            }
            ("routing", AskBody::Routing { .. }, None, None, Some(assignee)) if n <= 2000 => {
                Ok(Answer::Routing { assignee, note })
            }
            ("decision", AskBody::Decision { options, .. }, None, Some(choice), assignee)
                if n <= 2000
                    && options.contains(&choice)
                    && choice != Choice::Unknown
                    && (choice == Choice::Reassign) == assignee.is_some() =>
            {
                Ok(Answer::Decision {
                    choice,
                    assignee,
                    note,
                })
            }
            _ => Err(Error::Invalid),
        }
    }
}

fn quote(s: &str) -> String {
    format!("“{}”", s.replace('\n', "\n  "))
}
fn readable(s: &str) -> bool {
    !team::looks_secret(s) && !s.chars().any(|c| {
        matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            || (c.is_control() && c != '\n')
    })
}
fn continuation(usage: Option<Used>, unit: &str, language: Language) -> String {
    use Language::*;
    let mut text = match language {
        English => "Continue past this stop once for this work. ",
        Simplified => "允许这项工作本次超出限制，继续执行。",
        Traditional => "允許這項工作這次超出限制，繼續執行。",
    }
    .to_owned();
    let Some(Used {
        spend_micros: Some(amount),
        runs_of_unknown_cost,
        ..
    }) = usage
    else {
        text.push_str(match language {
            English => "The cost so far is unavailable.",
            Simplified => "目前无法查看这项工作的费用。",
            Traditional => "目前無法查看這項工作的費用。",
        });
        return text;
    };
    let value = format!("{}.{:06}", amount / 1_000_000, amount % 1_000_000);
    if unit != "credit" {
        text.push_str(&format!(
            "Reported cost on this item so far is {value} {}.",
            quote(unit)
        ));
        if runs_of_unknown_cost != Some(0) {
            text.push_str(" Some runs may have unreported costs.");
        }
        return text;
    }
    text.push_str(&match language {
        English => format!("Reported cost on this item so far is {value} credits."),
        Simplified => format!("这项工作目前已计入的费用为 {value} 额度。"),
        Traditional => format!("這項工作目前已計入的費用為 {value} 額度。"),
    });
    match runs_of_unknown_cost {
        Some(0) => {}
        None => text.push_str(match language {
            English => " Some runs may not be counted.",
            Simplified => "部分运行可能尚未计入。",
            Traditional => "部分執行可能尚未計入。",
        }),
        Some(n) => text.push_str(&match language {
            English if n == 1 => " 1 run used no NyxID credits.".into(),
            English => format!(" {n} runs used no NyxID credits."),
            Simplified => format!("有 {n} 次运行未使用 NyxID 额度。"),
            Traditional => format!("有 {n} 次執行未使用 NyxID 額度。"),
        }),
    }
    text
}

fn decision_reason(reason: StopReason, language: Language) -> Result<&'static str> {
    if language == Language::English {
        return stop(reason);
    }
    use StopReason::*;
    let (cn, tw) = match reason {
        Attempts => ("已达尝试次数上限。", "已達嘗試次數上限。"),
        Returns => ("已达退回次数上限。", "已達退回次數上限。"),
        Revisions => ("已达修改次数上限。", "已達修改次數上限。"),
        Handoffs => ("已达转交次数上限。", "已達轉交次數上限。"),
        Unclaimed => ("无人接手这项工作。", "沒有人接手這項工作。"),
        SpendPerRoot => ("已达这项目标的费用上限。", "已達這項目標的費用上限。"),
        SpendPerPeriod => ("已达本周期的费用上限。", "已達本週期的費用上限。"),
        RunsPerPeriod => ("已达本周期的运行次数上限。", "已達本週期的執行次數上限。"),
        SpendPerDay => ("已达每日费用上限。", "已達每日費用上限。"),
        RunsPerDay => ("已达每日运行次数上限。", "已達每日執行次數上限。"),
        BlockerFailed => ("依赖的工作未能完成。", "相依的工作未能完成。"),
        Declined => ("负责人拒绝了这项工作。", "負責人拒絕了這項工作。"),
        NoReviewer => ("没有可独立审核的人选。", "沒有可獨立審核的人選。"),
        _ => return Err(Error::Invalid),
    };
    Ok(if language == Language::Simplified {
        cn
    } else {
        tw
    })
}

async fn display(
    f: &delegated::WorkspaceFacts<'_>,
    ask: &Ask,
    answer: &Answer,
    language: Language,
) -> Result<String> {
    use Language::*;
    let recipient = match answer {
        Answer::Routing { assignee, .. }
        | Answer::Decision {
            assignee: Some(assignee),
            ..
        } => Some(assignee),
        _ => None,
    };
    let team = if matches!(ask.from, Sender::Agent(_)) || recipient.is_some() {
        Some(f.team().await?)
    } else {
        None
    };
    let name = |id: &AgentId| {
        team.as_ref()
            .and_then(|t| t.agents.iter().find(|a| &a.id == id))
            .map(|a| format!("{} ({})", quote(&a.name), a.id))
            .ok_or(Error::Changed)
    };
    let who = match &ask.from {
        Sender::Agent(id) => name(id)?,
        Sender::Member(id) => quote(
            &f.labels()
                .await?
                .into_iter()
                .find(|(m, _)| m == id)
                .ok_or(Error::Changed)?
                .1,
        ),
        Sender::System => match language {
            English => "The workspace",
            Simplified => "工作区",
            Traditional => "工作區",
        }
        .into(),
        _ => return Err(Error::Refused),
    };
    let workspace = quote(&f.info().name);
    let mut card = match language {
        English => format!("Workspace {workspace}. From {who}."),
        Simplified => format!("工作区{workspace}。来自{who}。"),
        Traditional => format!("工作區{workspace}。來自{who}。"),
    };
    let mut usage = None;
    if let Some(id) = &ask.work_item_id {
        let item = f.item(id.as_str()).await?;
        if item.id != *id || item.workspace_id != f.info().id {
            return Err(Error::Changed);
        }
        let label = match language {
            English => "Work ",
            Simplified | Traditional => "工作",
        };
        card.push_str(&format!("\n{label}{} ({})", quote(&item.title), item.key));
        usage = Some(item.usage);
    }
    let question = match &ask.body {
        AskBody::Question { text, choices, .. } => {
            let mut q = quote(text);
            if !choices.is_empty() {
                q.push_str(&format!(
                    "\nChoices: {}",
                    choices
                        .iter()
                        .map(|s| quote(s))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            }
            q
        }
        AskBody::Review { round, run_id } => {
            format!("Review round {round} ({run_id}). Is the submitted result acceptable?")
        }
        AskBody::Routing {
            declined_reason,
            unclaimed,
        } => format!(
            "Who should take this work? {}{}",
            if *unclaimed {
                "It was not claimed. "
            } else {
                ""
            },
            declined_reason.as_deref().map(quote).unwrap_or_default()
        ),
        AskBody::Decision { reason, detail, .. } => {
            let reason = decision_reason(*reason, language)?;
            let detail = detail.as_deref().map(quote).unwrap_or_default();
            match language {
                English => format!("{reason} What should happen next? {detail}"),
                Simplified => format!("{reason}接下来怎么做？{detail}"),
                Traditional => format!("{reason}接下來怎麼做？{detail}"),
            }
        }
        _ => return Err(Error::Invalid),
    };
    let mut response = match answer {
        Answer::Question { text, .. } => quote(text),
        Answer::Review { verdict, feedback } => format!(
            "{} {}",
            if *verdict == Verdict::Approve {
                "Approve."
            } else {
                "Request changes."
            },
            quote(feedback)
        ),
        Answer::Routing { note, .. } => format!("Assign this work. {}", quote(note)),
        Answer::Decision { choice, note, .. } => {
            let meaning = match choice {
                Choice::Continue => continuation(usage, &f.info().spend_unit, language),
                Choice::Cancel => "Cancel and end this work.".into(),
                Choice::Accept => "Accept the last submitted result and complete this work.".into(),
                Choice::Reassign => "Reassign this work and continue.".into(),
                _ => return Err(Error::Invalid),
            };
            format!("{meaning} {}", quote(note))
        }
        _ => return Err(Error::Invalid),
    };
    if let Some(Assignee::Agent(id)) = recipient {
        if team.as_ref().is_some_and(|team| {
            team.agents
                .iter()
                .any(|a| &a.id == id && guild::assignment::runs_commands(&a.supports))
        }) {
            return Err(Error::Invalid);
        }
        response.push_str(&format!("\nAssign to {}", name(id)?))
    }
    let label = match language {
        English => "Your proposed answer",
        Simplified => "你准备发送的答复",
        Traditional => "你準備傳送的答覆",
    };
    card.push_str(&format!("\n{question}\n{label}\n{response}"));
    Ok(card)
}

// A model may choose a proposed action, but it cannot write the person's
// decision note or take it from a previous turn or an agent event.
async fn decision_note(db: &Database, chat: &ChatAuthority, channel: bool) -> Result<String> {
    #[derive(Deserialize)]
    struct Input {
        text: String,
    }
    let input = db
        .collection::<Input>(assistant_message::COLLECTION_NAME)
        .find_one(doc! {
            "conversation_id":&chat.conversation_id,"user_id":&chat.user_id,
            "turn_id":chat.turn_id.as_ref().ok_or(Error::Refused)?,
            "role":"user","author":"owner","status":"completed",
            "origin": if channel {"channel"} else {"user"},
            "steering":null,"continuation_of":null,"retry_of":null,"automation_work":null,
            "voice":null,"turn_metadata.desktop_handoff_turn_id":null,
            "attachments.0":{"$exists":false},"media_event_ids.0":{"$exists":false}
        })
        .projection(doc! {"text":1})
        .await?
        .ok_or(Error::Refused)?;
    let text = input.text.trim();
    if text.is_empty()
        || text.starts_with(['>', '"', '“', '‘', '「', '『', '`'])
        || text.lines().any(|line| line.trim_start().starts_with('>'))
        || team::workspace_credential(text).is_some()
    {
        return Err(Error::Refused);
    }
    Ok(input.text)
}

pub(crate) type Delivery = (AssistantConversation, ChannelOrigin, String, String);
pub(crate) async fn prepare(
    state: &AppState,
    chat: &ChatAuthority,
    args: &Value,
) -> Result<(Value, Option<Box<Delivery>>)> {
    crate::services::assistant_team_tools::validate("workspace_answer", args)
        .map_err(|_| Error::Invalid)?;
    let binding = delegated::report_source(&state.db, chat)
        .await?
        .ok_or(Error::Refused)?;
    let channel = if binding == "owner" {
        None
    } else {
        let thread =
            assistant_nyxagent::get(&state.db, &chat.user_id, &chat.conversation_id).await?;
        let turn = thread.active_turn.ok_or(Error::Refused)?;
        let context = turn.channel_context.ok_or(Error::Refused)?;
        let origin = turn.asked_from.ok_or(Error::Refused)?;
        if Some(&turn.turn_id) != chat.turn_id.as_ref()
            || !context.original_message
            || context.guest
            || context.conversation_kind != "private"
            || context.channel_id != origin.nyxbot_channel_id
            || context.sender_kind != crate::models::channel_thread::ThreadSenderKind::Human
            || context.text_completeness.is_none_or(|t| t.truncated)
            || !context.source_attachment_ids.is_empty()
        {
            return Err(Error::Refused);
        }
        Some(Destination {
            origin,
            binding_hash: binding.clone(),
        })
    };
    let can_answer = enabled(state)
        && (!chat.is_orchestrator()
            || channel.is_some()
            || super::super::enabled(&state.db, &chat.user_id).await?);
    let reader = Box::pin(delegated::Facts::report(state, chat, &binding)).await?;
    if args
        .as_object()
        .is_some_and(|a| a.keys().all(|k| k == "cursor"))
    {
        let mut result = Box::pin(inbox::list(
            state,
            chat,
            &binding,
            &reader,
            args["cursor"].as_str(),
            can_answer,
        ))
        .await?;
        if can_answer
            && let Some(destination) = channel.as_ref()
            && result.get("display").is_some()
        {
            Box::pin(question_codes(
                state,
                chat,
                destination,
                &reader,
                &mut result,
            ))
            .await?;
        }
        reader.finish().await?;
        return Ok((result, None));
    }
    let mut req: Request = serde_json::from_value(args.clone()).map_err(|_| Error::Invalid)?;
    let place = reader
        .memberships()
        .iter()
        .find(|p| p.workspace_id == req.workspace_id)
        .ok_or(Error::Refused)?;
    let f = reader.select(place).await?;
    let ask = f.ask(&req.ask_id).await?;
    if ask.id != req.ask_id
        || ask.state != AskState::Open
        || (ask.work_item_id.is_none() && !matches!(ask.body, AskBody::Question { .. }))
        || ask.to != Party::Member(f.member.clone())
        || f.info().state != guild_client::contract::org::Lifecycle::Active
        || f.info().stopped.is_some()
    {
        return Err(Error::Changed);
    }
    let url = inbox::link(
        &state.config.frontend_url,
        &f.info().id,
        ask.work_item_id.as_ref(),
        &ask.id,
    );
    let fallback = |reason: &str| {
        json!({"status":"use_workspace_page","answer_url":url,
        "message":format!("{reason}, so please answer this question at {url}"),
        "instructions":"Give only this one sentence with the direct link in the person's language."})
    };
    if !can_answer || !supported(state).await {
        reader.finish().await?;
        return Ok((fallback("Chat answers are unavailable here"), None));
    }
    let decision = matches!(ask.body, AskBody::Decision { .. });
    if (decision || req.revision.is_some()) && req.revision != Some(ask.revision) {
        reader.finish().await?;
        return Ok((
            json!({"status":"refresh_required","instructions":"Read workspace_answer with {} again. The listed revision is missing or changed. Prepare a fresh review only if the owner's request still matches."}),
            None,
        ));
    }
    if decision || !chat.is_orchestrator() {
        let note = decision_note(&state.db, chat, channel.is_some()).await?;
        if decision && note.chars().count() > 2000 {
            reader.finish().await?;
            return Ok((fallback("The decision is too long for chat"), None));
        }
        req.text = Some(note);
    }
    let answer = req.answer(&ask.body)?;
    let language = if matches!(
        answer,
        Answer::Decision {
            choice: Choice::Continue,
            ..
        }
    ) && f.info().spend_unit == "credit"
    {
        let thread =
            assistant_nyxagent::get(&state.db, &chat.user_id, &chat.conversation_id).await?;
        if let Some(origin) = thread.active_turn.and_then(|t| t.asked_from) {
            crate::services::channel_notices::chat_language(
                &state.db,
                &origin.nyxbot_channel_id,
                &origin.partition,
            )
            .await?
            .unwrap_or_default()
        } else {
            thread.workspace_notice_language.unwrap_or_default()
        }
    } else {
        Language::English
    };
    let display = Box::pin(display(&f, &ask, &answer, language)).await?;
    if !readable(&display) || display.encode_utf16().count() > 3000 {
        reader.finish().await?;
        return Ok((
            fallback("The review cannot be displayed safely in chat"),
            None,
        ));
    }
    let proposal = AnswerToConfirm::new(&f.info().id, &ask, answer);
    let mut row = start(store::initial(chat)?, true);
    // Retries of one owner turn share a reservation and cannot extend it,
    // create another confirmation code or redeliver a channel review.
    if decision {
        row.id = format!(
            "{PREFIX}{}",
            canonical_digest(&json!([
                chat.user_id,
                chat.conversation_id,
                row.turn_id,
                proposal.workspace_id,
                proposal.ask_id,
                proposal.ask_revision
            ]))
        );
    }
    // Seal the exact share generation into the existing deployment binding.
    // Older servers cannot accept this specialist's confirmation as NyxBot.
    let mut deployment = deployment(state)?;
    if let Some(a) = reader.appointment(f.info().id.as_str(), f.member.as_str()) {
        deployment = canonical_digest(&json!([deployment, a.binding(&chat.conversation_id)]));
    }
    let offer = Offer {
        deployment,
        agent: chat.agent_id.clone(),
        channel,
        workspace: proposal.workspace_id,
        member: f.member.clone(),
        ask: proposal.ask_id,
        item: ask.work_item_id,
        revision: proposal.ask_revision,
        closed_choices: None,
        draft: Some(display),
        body: Some(proposal.body),
        decision: None,
    };
    reader.finish().await?;
    let thread = offer.live(state, &row).await?;
    offer.seal(state, &mut row).await?;
    let pending = json!({"status":"owner_confirmation_required","instructions":"The owner must confirm the proposed answer in this chat. Nothing was sent to the workspace. End the turn."});
    if let Err(error) = insert(state, &row).await {
        if !decision {
            return Err(error);
        }
        let Some(existing) = state
            .db
            .collection::<Proposal>(COLLECTION_NAME)
            .find_one(doc! {"_id":&row.id,"user_id":&row.user_id,"approved_at":null})
            .await?
        else {
            return Err(error);
        };
        let prior = Offer::open(state, &existing).await?;
        if prior.deployment != offer.deployment
            || prior.body != offer.body
            || prior.draft != offer.draft
            || prior.member != offer.member
            || prior.channel.as_ref().map(|d| &d.binding_hash)
                != offer.channel.as_ref().map(|d| &d.binding_hash)
        {
            return Err(Error::Changed);
        }
        return Ok((pending, None));
    }
    let delivery = if let Some(dest) = &offer.channel {
        let code = code(&row);
        let confirm = match language {
            Language::English => {
                format!("To send exactly this answer, reply yes {code} within 10 minutes.")
            }
            Language::Simplified => format!("要原样发送这条答复，请在 10 分钟内回复 yes {code}。"),
            Language::Traditional => {
                format!("若要原樣傳送這則答覆，請在 10 分鐘內回覆 yes {code}。")
            }
        };
        let text = format!(
            "{}\n{confirm}",
            offer.draft.as_deref().ok_or(Error::Changed)?
        );
        Some(Box::new((thread, dest.origin.clone(), text, row.id)))
    } else {
        None
    };
    Ok((pending, delivery))
}

// Reuse live notices from this private destination only. A list read never
// creates an answer or discloses the confirmation code of a draft.
async fn question_codes(
    state: &AppState,
    chat: &ChatAuthority,
    destination: &Destination,
    reader: &delegated::Facts<'_>,
    result: &mut Value,
) -> Result<()> {
    let Some(entries) = result["waiting_for_you"].as_array_mut() else {
        return Ok(());
    };
    if !entries.iter().any(|e| e["kind"] == "question") {
        return Ok(());
    }
    let mut notices=state.db.collection::<Proposal>(COLLECTION_NAME).find(doc!{
        "user_id":&chat.user_id,"conversation_id":&chat.conversation_id,"phase":"proposal",
        "proposal_id":{"$regex":"^answer-Q"},"approved_at":null,"expires_at":{"$gt":bson::DateTime::now()}
    }).sort(doc!{"created_at":-1}).limit(30).await?;
    while let Some(row) = notices.try_next().await? {
        let Ok(offer) = Offer::open(state, &row).await else {
            continue;
        };
        let Some(to) = &offer.channel else {
            continue;
        };
        if !reader
            .memberships()
            .iter()
            .any(|m| m.workspace_id == offer.workspace && m.member_id == offer.member)
            || offer.agent != chat.agent_id
            || offer.draft.is_some()
            || offer.body.is_some()
            || to.binding_hash != destination.binding_hash
            || to.origin.nyxbot_channel_id != destination.origin.nyxbot_channel_id
            || to.origin.partition != destination.origin.partition
            || to.origin.platform != destination.origin.platform
        {
            continue;
        }
        if let Some(entry) = entries.iter_mut().find(|e| {
            e["kind"] == "question"
                && e.get("question_code").is_none()
                && e["workspace_id"] == offer.workspace.as_str()
                && e["ask_id"] == offer.ask.as_str()
                && e["revision"] == json!(offer.revision)
                && e["item"] == json!(offer.item)
        }) && offer.live(state, &row).await.is_ok()
        {
            entry["question_code"] = json!(code(&row));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuing_names_the_limit_and_distinguishes_incomplete_cost_from_zero() {
        assert_eq!(
            stop(StopReason::Attempts).unwrap(),
            "The attempt limit was reached."
        );
        assert!(stop(StopReason::Unknown).is_err());
        use Language::*;
        let mut usage = Used::default();
        assert!(continuation(Some(usage), "credit", English).contains("unavailable"));
        assert_eq!(
            continuation(None, "credit", Simplified),
            "允许这项工作本次超出限制，继续执行。目前无法查看这项工作的费用。"
        );
        usage.spend_micros = Some(0);
        assert!(
            continuation(Some(usage), "credit", English).contains("Some runs may not be counted")
        );
        usage.runs_of_unknown_cost = Some(1);
        assert!(
            continuation(Some(usage), "credit", English).contains("1 run used no NyxID credits.")
        );
        assert_eq!(
            continuation(Some(usage), "USD", English),
            "Continue past this stop once for this work. Reported cost on this item so far is 0.000000 “USD”. Some runs may have unreported costs."
        );
        usage.spend_micros = Some(257000);
        usage.runs_of_unknown_cost = Some(2);
        assert_eq!(
            continuation(Some(usage), "credit", English),
            "Continue past this stop once for this work. Reported cost on this item so far is 0.257000 credits. 2 runs used no NyxID credits."
        );
        assert_eq!(
            continuation(Some(usage), "credit", Simplified),
            "允许这项工作本次超出限制，继续执行。这项工作目前已计入的费用为 0.257000 额度。有 2 次运行未使用 NyxID 额度。"
        );
        assert_eq!(
            continuation(Some(usage), "credit", Traditional),
            "允許這項工作這次超出限制，繼續執行。這項工作目前已計入的費用為 0.257000 額度。有 2 次執行未使用 NyxID 額度。"
        );
        usage.runs_of_unknown_cost = Some(0);
        usage.spend_micros = Some(2_000_001);
        assert!(continuation(Some(usage), "credit", English).ends_with("2.000001 credits."));
    }
}
