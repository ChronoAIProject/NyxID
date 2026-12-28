//! Build the text for the person from the same typed answer we serialize.
//! The model never supplies a summary or a confirmation code.
use super::*;
use guild_client::contract::{
    ask::StopReason,
    common::{Actor as Sender, Assignee, Used},
    ids::AgentId,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    workspace_id: WorkspaceId,
    ask_id: AskId,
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
            ("question", AskBody::Question { .. }, None, None, None)
                if !note.trim().is_empty() && n <= 20000 =>
            {
                Ok(Answer::Question { text: note })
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
fn reported_cost(usage: Option<Used>, unit: &str) -> String {
    let Some(Used {
        spend_micros: Some(amount),
        runs_of_unknown_cost,
        ..
    }) = usage
    else {
        return "The cost so far is unavailable.".into();
    };
    let mut cost = format!(
        "Reported cost on this item so far is {}.{:06} {}.",
        amount / 1_000_000,
        amount % 1_000_000,
        quote(unit)
    );
    if runs_of_unknown_cost != Some(0) {
        cost.push_str(" Some runs may have unreported costs.");
    }
    cost
}

fn stop(reason: StopReason) -> Result<&'static str> {
    use crate::services::guild::refusals;
    Ok(match reason {
        StopReason::BlockerFailed => "Work it depends on failed.",
        StopReason::Declined => "The assignee declined this work.",
        StopReason::AssigneeGone => "The assignee is no longer available.",
        StopReason::NoReviewer => "No independent reviewer is available.",
        _ => refusals::message(refusals::code(Some(reason))).ok_or(Error::Invalid)?,
    })
}

async fn display(f: &delegated::WorkspaceFacts<'_>, ask: &Ask, answer: &Answer) -> Result<String> {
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
        Sender::System => "The workspace".into(),
        _ => return Err(Error::Refused),
    };
    let mut card = format!("Workspace {}. From {who}.", quote(&f.info().name));
    let mut usage = None;
    if let Some(id) = &ask.work_item_id {
        let item = f.item(id.as_str()).await?;
        if item.id != *id || item.workspace_id != f.info().id {
            return Err(Error::Changed);
        }
        card.push_str(&format!("\nWork {} ({})", quote(&item.title), item.key));
        usage = Some(item.usage);
    }
    let question = match &ask.body {
        AskBody::Question { text, choices } => {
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
        AskBody::Decision { reason, detail, .. } => format!(
            "{} What should happen next? {}",
            stop(*reason)?,
            detail.as_deref().map(quote).unwrap_or_default()
        ),
        _ => return Err(Error::Invalid),
    };
    let mut response = match answer {
        Answer::Question { text } => quote(text),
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
                Choice::Continue => format!(
                    "Continue past this stop once for this work. {}",
                    reported_cost(usage, &f.info().spend_unit)
                ),
                Choice::Cancel => "Cancel and end this work.".into(),
                Choice::Accept => "Complete this work with the last submitted result.".into(),
                Choice::Reassign => "Reassign this work and continue.".into(),
                _ => return Err(Error::Invalid),
            };
            format!("{meaning} {}", quote(note))
        }
        _ => return Err(Error::Invalid),
    };
    if let Some(Assignee::Agent(id)) = recipient {
        response.push_str(&format!("\nAssign to {}", name(id)?))
    }
    card.push_str(&format!("\n{question}\nYour proposed answer\n{response}"));
    Ok(card)
}

pub(crate) type Delivery = (AssistantConversation, ChannelOrigin, String, String);
pub(crate) async fn prepare(
    state: &AppState,
    chat: &ChatAuthority,
    args: &Value,
) -> Result<(Value, Option<Box<Delivery>>)> {
    crate::services::assistant_team_tools::validate("workspace_answer", args)
        .map_err(|_| Error::Invalid)?;
    let req: Request = serde_json::from_value(args.clone()).map_err(|_| Error::Invalid)?;
    let binding = delegated::source(&state.db, chat)
        .await?
        .ok_or(Error::Refused)?;
    let fallback = json!({"status":"use_workspace_page","instructions":"Open the current question in Workspaces. Nothing was sent."});
    if (binding == "owner" && !super::super::enabled(&state.db, &chat.user_id).await?)
        || !supported(state).await
    {
        return Ok((fallback, None));
    }
    let reader = delegated::Facts::open(state, chat, &binding).await?;
    let place = reader
        .memberships()
        .iter()
        .find(|p| p.workspace_id == req.workspace_id)
        .ok_or(Error::Refused)?;
    let f = reader.select(place).await?;
    let ask = f.ask(&req.ask_id).await?;
    if ask.id != req.ask_id
        || ask.state != AskState::Open
        || ask.to != Party::Member(f.member.clone())
        || f.info().state != guild_client::contract::org::Lifecycle::Active
        || f.info().stopped.is_some()
    {
        return Err(Error::Changed);
    }
    let answer = req.answer(&ask.body)?;
    let display = display(&f, &ask, &answer).await?;
    if !readable(&display) || display.encode_utf16().count() > 3000 {
        return Ok((fallback, None));
    }
    let proposal = AnswerToConfirm::new(&f.info().id, &ask, answer);
    let mut row = start(store::initial(chat)?, true);
    let mut offer = Offer {
        deployment: deployment(state)?,
        agent: chat.agent_id.clone(),
        channel: None,
        workspace: proposal.workspace_id,
        member: f.member.clone(),
        ask: proposal.ask_id,
        item: ask.work_item_id,
        revision: proposal.ask_revision,
        draft: Some(display),
        body: Some(proposal.body),
        decision: None,
    };
    reader.finish().await?;
    if binding != "owner" {
        let thread =
            assistant_nyxagent::get(&state.db, &chat.user_id, &chat.conversation_id).await?;
        let turn = thread.active_turn.ok_or(Error::Refused)?;
        let context = turn.channel_context.ok_or(Error::Refused)?;
        if !context.original_message
            || context.guest
            || context.conversation_kind != "private"
            || context.sender_kind != crate::models::channel_thread::ThreadSenderKind::Human
        {
            return Err(Error::Refused);
        }
        offer.channel = Some(Destination {
            origin: turn.asked_from.ok_or(Error::Refused)?,
            binding_hash: binding,
        });
    }
    let thread = offer.live(state, &row).await?;
    offer.seal(state, &mut row).await?;
    insert(state, &row).await?;
    let delivery = if let Some(dest) = &offer.channel {
        let text = format!(
            "{}\nTo send exactly this answer, reply yes {} within 10 minutes.",
            offer.draft.as_deref().ok_or(Error::Changed)?,
            code(&row)
        );
        Some(Box::new((thread, dest.origin.clone(), text, row.id)))
    } else {
        None
    };
    Ok((
        json!({"status":"owner_confirmation_required","instructions":"The owner must confirm the proposed answer in this chat. Nothing was sent to the workspace. End the turn."}),
        delivery,
    ))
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
        let mut usage = Used::default();
        assert!(reported_cost(Some(usage), "credit").contains("unavailable"));
        usage.spend_micros = Some(0);
        assert!(reported_cost(Some(usage), "credit").contains("unreported"));
        usage.runs_of_unknown_cost = Some(1);
        assert!(reported_cost(Some(usage), "credit").contains("unreported"));
        usage.runs_of_unknown_cost = Some(0);
        usage.spend_micros = Some(2_000_001);
        assert_eq!(
            reported_cost(Some(usage), "credit"),
            "Reported cost on this item so far is 2.000001 “credit”."
        );
    }
}
