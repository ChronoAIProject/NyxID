//! Transcript text for a person. The model receives the original JSON projection.
use super::*;
use crate::models::guild_link::Communication;
use crate::services::guild::owners;

const PAUSED: &str =
    "This chat reached its limit for automatic workspace replies. Send a message here to continue.";

// Web and mobile render plain text. Only the server starts an unindented
// line or closes a quoted value. Keep links, filenames and code copyable.
fn quoted(raw: &str) -> String {
    if !safe(raw) {
        return "“withheld”".into();
    }
    let mut text = String::from("“");
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '“' | '”' => text.push('"'),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\r' | '\n' | '\u{0085}' | '\u{2028}' | '\u{2029}' => text.push_str("\n  "),
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => {}
            c if c.is_control() => {}
            c => text.push(c),
        }
    }
    text.push('”');
    text
}

fn sentence(raw: &str) -> String {
    let mut text = quoted(raw);
    if !text
        .trim_end_matches('”')
        .ends_with(['.', '!', '?', '。', '！', '？'])
    {
        text.push('.');
    }
    text
}

fn agent(name: Option<&str>) -> String {
    match name.filter(|s| !s.trim().is_empty() && !team::looks_secret(s)) {
        Some("Workspace agent" | "[withheld]") | None => "A workspace agent".into(),
        Some(name) => format!("Workspace agent {}", quoted(name)),
    }
}

async fn sender(a: &Access, actor: &Value) -> String {
    match (actor["type"].as_str(), actor["id"].as_str()) {
        (Some("agent"), Some(id)) => agent(
            contacts::agent_label(a, id)
                .await
                .ok()
                .as_ref()
                .map(|p| p.name.as_str()),
        ),
        (Some("member"), _) => "A workspace member".into(),
        (Some("department"), _) => "The assigned department".into(),
        _ => "The workspace".into(),
    }
}

#[derive(Clone, Default)]
pub(crate) struct Notice {
    pub text: String,
    pub labels: Vec<crate::models::assistant_message::WorkspaceAgentLabel>,
}

impl Notice {
    pub fn metadata(&self) -> Option<crate::models::assistant_message::TurnMetadata> {
        (!self.labels.is_empty()).then(|| crate::models::assistant_message::TurnMetadata {
            workspace_labels: self.labels.clone(),
            ..Default::default()
        })
    }

    // Capture the exact range as the server adds a sender. Never search
    // the title or the body for somebody's name when rendering history.
    fn speaker(&mut self, a: &Access, who: &str, id: Option<&str>) {
        if let Some(name) = who
            .strip_prefix("Workspace agent “")
            .and_then(|s| s.strip_suffix('”'))
            && let Some(id) = id
            && let Some(owner) = a
                .profiles
                .lock()
                .unwrap()
                .get(id)
                .and_then(|p| p.owner.clone())
            && let Some(label) = a.label(&owner, &format!("{}Workspace agent “", self.text), name)
        {
            self.labels.push(label);
        }
        self.text.push_str(who);
    }
}

impl From<String> for Notice {
    fn from(text: String) -> Self {
        Self {
            text,
            ..Default::default()
        }
    }
}

async fn question(a: &Access, title: &str, data: &Value) -> Notice {
    let who = sender(a, &data["sender"]).await;
    let text = quoted(data["question"].as_str().unwrap_or_default());
    let mut line = Notice::default();
    if data["sender"]["type"] == "member"
        && let Some(id) = data["sender"]["id"].as_str()
    {
        line.text.push_str(owners::MEMBER_SPEAKER);
        line.labels.push(owners::member_speaker(&a.workspace, id));
    } else {
        line.speaker(a, &who, data["sender"]["id"].as_str());
    }
    line.text.push_str(&format!(" asks about {title}. {text}"));
    let choices: Vec<_> = data["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(quoted)
        .collect();
    if !choices.is_empty() {
        line.text
            .push_str(&format!(" The choices are {}.", choices.join(", ")));
    }
    line
}

pub(super) async fn part_question(
    a: &Access,
    part: &str,
    goal: &str,
    data: &Value,
    url: &str,
) -> Notice {
    let mut line = question(a, &quoted(part), data).await;
    let reply = format!("\nNyxBot can’t answer for you. Answer here: {url}");
    line.text
        .push_str(&format!(" This is part of {}.{reply}", quoted(goal)));
    if !safe(&line.text) {
        line = question(
            a,
            &quoted(part),
            &json!({"sender":data["sender"], "question":WITHHELD}),
        )
        .await;
        line.text
            .push_str(&format!(" This is part of {}.{reply}", quoted(goal)));
        if !safe(&line.text) {
            return WITHHELD.to_owned().into();
        }
    }
    line
}

async fn work(a: &Access, title: &str, data: &Value) -> Notice {
    let mut notice = Notice::default();
    let title = quoted(title);
    if let Some(text) = data["message"].as_str() {
        let id = data["sender"]["id"].as_str();
        if data["sender"]["type"] == "member" {
            notice.text.push_str(owners::MEMBER_SPEAKER);
            if let Some(id) = id {
                notice.labels.push(owners::member_speaker(&a.workspace, id));
            }
        } else {
            notice.speaker(a, &agent(data["name"].as_str()), id);
        }
        notice
            .text
            .push_str(&format!(" wrote about {title}. {}", quoted(text)));
        return notice;
    }
    if data["question"].is_string() {
        return question(a, &title, data).await;
    }
    if let Some(questions) = data["questions"].as_array() {
        let mut lines = Vec::new();
        for batch in questions.chunks(4) {
            let reads = batch.iter().map(|q| question(a, &title, q));
            lines.extend(futures::future::join_all(reads).await);
        }
        for mut line in lines {
            if !notice.text.is_empty() {
                notice.text.push('\n');
            }
            let offset = notice.text.len() as u32;
            for label in &mut line.labels {
                label.start += offset;
                label.end += offset;
            }
            notice.labels.extend(line.labels);
            notice.text.push_str(&line.text);
        }
        return notice;
    }
    if let Some(reason) = data["authorization_needed"].as_str() {
        let who = sender(a, &data["assignee"]).await;
        notice.speaker(a, &who, data["assignee"]["id"].as_str());
        notice.text.push_str(&format!(
            " needs approval to continue {title}. {}",
            quoted(reason)
        ));
        return notice;
    }
    if data["decision_needed"] == true {
        return format!("{title} is waiting for a decision.").into();
    }
    match data["status"].as_str() {
        Some("completed" | "failed") => {
            let done = data["status"] == "completed";
            let status = if done {
                "is done"
            } else if data["failure_code"] == "cannot_complete" {
                "could not be completed"
            } else {
                "failed"
            };
            notice.text = format!("{title} {status} in {}.", quoted(&a.info.name));
            if let Some(text) = data[if done { "result" } else { "failure" }].as_str() {
                let who = sender(a, &data["assignee"]).await;
                notice.text.push(' ');
                notice.speaker(a, &who, data["assignee"]["id"].as_str());
                notice
                    .text
                    .push_str(&format!(" reported {}", sentence(text)));
            }
            notice
        }
        Some("canceled") => format!("{title} was canceled.").into(),
        Some("rejected") => format!("{title} was rejected.").into(),
        _ => format!("There is an update about {title}.").into(),
    }
}

// Outgoing requests have no creator binding for their own work item.
// Use the same agent's authorized read, or omit the label if access changed.
async fn topic(a: &Access, row: &Link) -> String {
    match row.communication.as_ref() {
        Some(Communication::Coordinator { .. }) => {
            format!(" about the workspace {}", quoted(&a.info.name))
        }
        Some(edge) => {
            if let Some(item) = edge.item()
                && let Ok(w) = a.client.get_work_item(&a.workspace, item).await
                && w.workspace_id == a.workspace
                && w.id.as_str() == item
            {
                return format!(" about {}", quoted(&w.title));
            }
            String::new()
        }
        _ => String::new(),
    }
}

async fn answer(a: &Access, reply: &answers::Reply, topic: &str) -> Notice {
    let mut notice = Notice::default();
    let id = match &reply.by {
        Some(Party::Agent(id)) => Some(id.as_str()),
        _ => None,
    };
    let data = &reply.data;
    if let Some(text) = reply
        .notice_text
        .as_deref()
        .or_else(|| data["answer"].as_str())
    {
        let who = match &reply.by {
            Some(Party::Agent(_)) => agent(data["from"].as_str()),
            Some(Party::Member(_)) => "A workspace member".into(),
            None => "Someone in the workspace".into(),
        };
        notice.speaker(a, &who, id);
        notice
            .text
            .push_str(&format!(" answered your question{topic}. {}", quoted(text)));
        return notice;
    }
    notice.text = if data["state"] == "canceled" {
        format!("Your question{topic} was canceled.")
    } else {
        format!("Your question{topic} was passed on.")
    };
    if reply.by.is_some() {
        let who = sender(a, &json!(reply.by)).await;
        let why = match data["reason"].as_str().unwrap_or_default() {
            "no_credit" => "had no credit available",
            "agent_stopped" => "was stopped",
            "no_model" => "had no model available",
            "limit_reached" => "reached a limit",
            "took_too_long" => "ran out of time",
            "needs_person" => "needed a person to answer",
            "cannot_judge" => "could not judge the result",
            "" => "did not answer",
            _ => "could not answer",
        };
        notice.text.push(' ');
        notice.speaker(a, &who, id);
        notice.text.push_str(&format!(" {why}."));
    }
    notice
}

impl Update {
    #[cfg(test)]
    pub(in crate::services::guild::requester) async fn notice(
        &self,
        a: &Access,
        row: &Link,
        paused: bool,
    ) -> String {
        self.display(a, row, paused).await.text
    }

    pub(in crate::services::guild::requester) async fn display(
        &self,
        a: &Access,
        row: &Link,
        paused: bool,
    ) -> Notice {
        let mut notice = if self.data().is_some_and(|data| !safe(&data.to_string()))
            || matches!(self, Self::Work {title, ..} if !safe(title))
        {
            WITHHELD.to_owned().into()
        } else {
            match self {
                Self::Work { title, data } => work(a, title, data).await,
                Self::Answer(reply) => answer(a, reply, &topic(a, row).await).await,
                Self::Paused(message) => message.clone().into(),
                Self::RunEnded =>
                    "That run ended. Would you like to start the work again with the new instruction?".to_owned().into(),
                Self::Limit(message) => {
                    let kind = if row
                        .communication
                        .as_ref()
                        .is_some_and(Communication::question)
                    {
                        "question"
                    } else {
                        "message"
                    };
                    format!(
                        "Your {kind}{} could not be sent because the workspace reached its limit.{}",
                        topic(a, row).await, if *message == outgoing::LIMIT_NOTICE {String::new()} else {format!(" {message}")}
                    )
                    .into()
                }
            }
        };
        let suffix = if paused {
            format!("\n{PAUSED}")
        } else {
            String::new()
        };
        notice.text.push_str(&suffix);
        if safe(&notice.text) {
            notice
        } else {
            format!("{WITHHELD}{suffix}").into()
        }
    }
}
