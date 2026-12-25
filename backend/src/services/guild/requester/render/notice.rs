//! Transcript text for a person. The model receives the original JSON projection.
use super::*;
use crate::models::guild_link::Communication;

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

fn agent(name: Option<&str>) -> String {
    match name.filter(|s| !s.trim().is_empty() && !team::looks_secret(s)) {
        Some("Workspace agent" | "[withheld]") | None => "A workspace agent".into(),
        Some(name) => format!("Workspace agent {}", quoted(name)),
    }
}

async fn sender(a: &Access, actor: &Value) -> String {
    match (actor["type"].as_str(), actor["id"].as_str()) {
        (Some("agent"), Some(id)) => agent(contacts::agent_label(a, id).await.ok().as_deref()),
        (Some("member"), _) => "A workspace member".into(),
        (Some("department"), _) => "The assigned department".into(),
        _ => "The workspace".into(),
    }
}

async fn question(a: &Access, title: &str, data: &Value) -> String {
    let who = sender(a, &data["sender"]).await;
    let text = quoted(data["question"].as_str().unwrap_or_default());
    let mut line = format!("{who} asks about {title}. {text}");
    let choices: Vec<_> = data["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(quoted)
        .collect();
    if !choices.is_empty() {
        line.push_str(&format!(" The choices are {}.", choices.join(", ")));
    }
    line
}

async fn work(a: &Access, title: &str, data: &Value) -> String {
    let title = quoted(title);
    if let Some(text) = data["message"].as_str() {
        let who = agent(data["name"].as_str());
        return format!("{who} wrote about {title}. {}", quoted(text));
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
        return lines.join("\n");
    }
    if let Some(reason) = data["authorization_needed"].as_str() {
        let who = sender(a, &data["assignee"]).await;
        return format!(
            "{who} needs approval to continue {title}. {}",
            quoted(reason)
        );
    }
    if data["decision_needed"] == true {
        return format!("{title} is waiting for a decision.");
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
            let mut line = format!("{title} {status} in {}.", quoted(&a.info.name));
            if let Some(text) = data[if done { "result" } else { "failure" }].as_str() {
                let who = sender(a, &data["assignee"]).await;
                line.push_str(&format!(" {who} reported {}.", quoted(text)));
            }
            line
        }
        Some("canceled") => format!("{title} was canceled."),
        Some("rejected") => format!("{title} was rejected."),
        _ => format!("There is an update about {title}."),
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

async fn answer(a: &Access, reply: &answers::Reply, topic: &str) -> String {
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
        return format!("{who} answered your question{topic}. {}", quoted(text));
    }
    let mut line = if data["state"] == "canceled" {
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
        line.push_str(&format!(" {who} {why}."));
    }
    line
}

impl Update {
    pub(in crate::services::guild::requester) async fn notice(
        &self,
        a: &Access,
        row: &Link,
        paused: bool,
    ) -> String {
        let text = if self.data().is_some_and(|data| !safe(&data.to_string()))
            || matches!(self, Self::Work {title, ..} if !safe(title))
        {
            WITHHELD.into()
        } else {
            match self {
                Self::Work { title, data } => work(a, title, data).await,
                Self::Answer(reply) => answer(a, reply, &topic(a, row).await).await,
                Self::Limit => {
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
                        "Your {kind}{} could not be sent because the workspace reached its limit.",
                        topic(a, row).await
                    )
                }
            }
        };
        let suffix = if paused {
            format!("\n{PAUSED}")
        } else {
            String::new()
        };
        let notice = format!("{text}{suffix}");
        if safe(&notice) {
            notice
        } else {
            format!("{WITHHELD}{suffix}")
        }
    }
}
