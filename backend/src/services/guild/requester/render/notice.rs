//! Transcript text for a person. The model receives the original JSON projection.
use super::*;
use crate::models::guild_link::Communication;
use crate::services::guild::owners;

use Language::{English, Simplified, Traditional};

pub(super) fn withheld(language: Language) -> &'static str {
    match language {
        English => WITHHELD,
        Simplified => "无法安全显示这条工作区更新。",
        Traditional => "無法安全顯示這則工作區更新。",
    }
}

const PAUSED: &str =
    "This chat reached its limit for automatic workspace replies. Send a message here to continue.";

// Web and mobile render plain text. Only the server starts an unindented
// line or closes a quoted value. Keep links, filenames and code copyable.
fn quoted(raw: &str) -> String {
    quote(raw, English)
}

fn quote(raw: &str, language: Language) -> String {
    if !safe(raw) {
        return match language {
            English => "“withheld”",
            Simplified => "“已隐藏”",
            Traditional => "“已隱藏”",
        }
        .into();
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

pub(crate) fn choice_prompt(choices: &[String], language: Language) -> String {
    let list = choices
        .iter()
        .map(|s| quote(s, language))
        .collect::<Vec<_>>();
    match language {
        English => format!(
            "Try the same code again with one of these answers ({}).",
            list.join(", ")
        ),
        Simplified => format!(
            "请从以下答案中选择一个，用相同的代码重新回复（{}）。",
            list.join("、")
        ),
        Traditional => format!(
            "請從以下答案中選擇一個，用相同的代碼重新回覆（{}）。",
            list.join("、")
        ),
    }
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

fn agent(name: Option<&str>, language: Language) -> String {
    match name.filter(|s| !s.trim().is_empty() && !team::looks_secret(s)) {
        Some("Workspace agent" | "[withheld]") | None => match language {
            English => "A workspace agent",
            Simplified => "一位工作区智能体",
            Traditional => "一位工作區代理程式",
        }
        .into(),
        Some(name) => {
            let prefix = match language {
                English => "Workspace agent ",
                Simplified => "工作区智能体",
                Traditional => "工作區代理程式",
            };
            format!("{prefix}{}", quote(name, language))
        }
    }
}

async fn sender(a: &Access, actor: &Value, language: Language) -> String {
    match (actor["type"].as_str(), actor["id"].as_str()) {
        (Some("agent"), Some(id)) => agent(
            contacts::agent_label(a, id)
                .await
                .ok()
                .as_ref()
                .map(|p| p.name.as_str()),
            language,
        ),
        (Some("member"), _) => owners::member_role(language).into(),
        (Some("department"), _) => match language {
            English => "The assigned department",
            Simplified => "负责的部门",
            Traditional => "負責的部門",
        }
        .into(),
        _ => match language {
            English => "The workspace",
            Simplified => "工作区",
            Traditional => "工作區",
        }
        .into(),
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

    pub(in crate::services::guild::requester) fn reply_instructions(
        &mut self,
        language: Language,
        code: Option<&str>,
        closed: bool,
        url: &str,
    ) {
        self.text.push_str(&match (language, code) {
            (English, Some(code)) if closed => format!("\nTo answer, start with {code} and a space. Choose one of the listed answers. This code works for 7 days.\nAnswer here: {url}"),
            (Simplified, Some(code)) if closed => format!("\n回复时，请先输入 {code} 和一个空格，再输入一个列出的答案。此代码 7 天内有效。\n也可以在这里回答：{url}"),
            (Traditional, Some(code)) if closed => format!("\n回覆時，請先輸入 {code} 和一個空格，再輸入一個列出的答案。此代碼 7 天內有效。\n也可以在這裡回答：{url}"),
            (English, Some(code)) => format!("\nTo answer, start with {code} and a space. Your exact words go to the workspace. This code works for 7 days.\nAnswer here: {url}"),
            (Simplified, Some(code)) => format!("\n回复时，请先输入 {code} 和一个空格，再写下答案。工作区会收到你的原话。此代码 7 天内有效。\n也可以在这里回答：{url}"),
            (Traditional, Some(code)) => format!("\n回覆時，請先輸入 {code} 和一個空格，再寫下答案。工作區會收到你的原話。此代碼 7 天內有效。\n也可以在這裡回答：{url}"),
            (English, None) => format!("\nNyxBot can’t answer for you. Answer here: {url}"),
            (Simplified, None) => format!("\nNyxBot 不能替你回答。请在这里回答：{url}"),
            (Traditional, None) => format!("\nNyxBot 不能替你回答。請在這裡回答：{url}"),
        });
    }

    // Capture the exact range as the server adds a sender. Never search
    // the title or the body for somebody's name when rendering history.
    fn speaker(&mut self, a: &Access, who: &str, id: Option<&str>) {
        if let Some((prefix, name)) = who.split_once('“')
            && let Some(name) = name.strip_suffix('”')
            && let Some(id) = id
            && let Some(owner) = a
                .profiles
                .lock()
                .unwrap()
                .get(id)
                .and_then(|p| p.owner.clone())
            && let Some(label) = a.label(&owner, &format!("{}{prefix}“", self.text), name)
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

// Only a server line can introduce the reason. The note stays quoted
// and indented, including if it looks like a link or a reply command.
fn movement(line: &mut String, data: &Value, language: Language) {
    if data["passed_on"] != true {
        return;
    }
    if language != English {
        let traditional = language == Traditional;
        let (cn, tw) = match data["pass_reason"].as_str() {
            Some("no_credit") => ("额度不足。", "額度不足。"),
            Some("agent_stopped") => ("智能体不可用。", "代理程式無法使用。"),
            Some("no_model") => ("没有可用模型。", "沒有可用模型。"),
            Some("limit_reached") => ("已达到上限。", "已達到上限。"),
            Some("took_too_long") => ("智能体超时了。", "代理程式逾時了。"),
            Some("cannot_judge") => ("智能体无法判断结果。", "代理程式無法判斷結果。"),
            Some("needs_person") => ("需要由人来回答。", "需要由人來回答。"),
            Some("no_answer_in_time") => ("未能及时收到回答。", "未能及時收到回答。"),
            Some("gone") => ("原接收者已离开。", "原接收者已離開。"),
            Some("no_access") => ("原接收者没有权限。", "原接收者沒有權限。"),
            Some("disconnected") => (
                "智能体已离线或未连接工作区。",
                "代理程式已離線或未連線至工作區。",
            ),
            Some("not_independent") => (
                "需要由未参与这项工作的人审核。",
                "需要由未參與這項工作的人審核。",
            ),
            Some("not_coordinator") => ("智能体已不再是协调员。", "代理程式已不再是協調員。"),
            Some("other") => ("智能体无法回答。", "代理程式無法回答。"),
            _ => ("", ""),
        };
        line.push_str(if traditional {
            "\n問題已轉交。"
        } else {
            "\n问题已转交。"
        });
        line.push_str(if traditional { tw } else { cn });
        if let Some(note) = data["pass_note"].as_str() {
            line.push_str(if traditional {
                "代理程式備註："
            } else {
                "智能体备注："
            });
            line.push_str(&quote(note, language));
        }
        return;
    }
    line.push_str("\nThe question moved.");
    if let Some(why) = data["previous_recipient"].as_str() {
        line.push_str(&format!(" The previous recipient {why}."));
    }
    agent_note(line, data);
}

fn agent_note(line: &mut String, data: &Value) {
    if let Some(note) = data["pass_note"].as_str() {
        line.push_str(&format!(" Agent note: {}", quoted(note)));
    }
}

async fn question(
    a: &Access,
    title: &str,
    data: &Value,
    language: Language,
    context: &str,
) -> Notice {
    let who = sender(a, &data["sender"], language).await;
    let text = quote(data["question"].as_str().unwrap_or_default(), language);
    let mut line = Notice::default();
    if data["sender"]["type"] == "member"
        && let Some(id) = data["sender"]["id"].as_str()
    {
        line.text.push_str(&who);
        line.labels.push(owners::member_speaker(&a.workspace, id));
    } else {
        line.speaker(a, &who, data["sender"]["id"].as_str());
    }
    line.text.push_str(&match language {
        English => format!(" asks about {title}. {text}"),
        Simplified => format!("就{title}提问：{text}"),
        Traditional => format!("就{title}提問：{text}"),
    });
    let choices: Vec<_> = data["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| quote(s, language))
        .collect();
    if !choices.is_empty() {
        line.text.push_str(&match language {
            English => format!(" The choices are {}.", choices.join(", ")),
            Simplified => format!(" 可选答案：{}。", choices.join("、")),
            Traditional => format!(" 可選答案：{}。", choices.join("、")),
        });
    }
    line.text.push_str(context);
    movement(&mut line.text, data, language);
    line
}

pub(super) async fn part_question(
    a: &Access,
    part: &str,
    goal: &str,
    data: &Value,
    language: Language,
) -> Notice {
    let part = quote(part, language);
    let goal = quote(goal, language);
    let context = match language {
        English => format!(" This is part of {goal}."),
        Simplified => format!(" 这是{goal}的一部分。"),
        Traditional => format!(" 這是{goal}的一部分。"),
    };
    let mut line = question(a, &part, data, language, &context).await;
    if !safe(&line.text) {
        line = question(
            a,
            &part,
            &json!({"sender":data["sender"], "question":withheld(language)}),
            language,
            &context,
        )
        .await;
        if !safe(&line.text) {
            return withheld(language).to_owned().into();
        }
    }
    line
}

async fn work(a: &Access, title: &str, data: &Value, language: Language) -> Notice {
    let mut notice = Notice::default();
    let title = quote(title, language);
    if let Some(text) = data["message"].as_str() {
        let id = data["sender"]["id"].as_str();
        if data["sender"]["type"] == "member" {
            notice.text.push_str(owners::member_role(language));
            if let Some(id) = id {
                notice.labels.push(owners::member_speaker(&a.workspace, id));
            }
        } else {
            notice.speaker(a, &agent(data["name"].as_str(), language), id);
        }
        let text = quote(text, language);
        notice.text.push_str(&match language {
            English => format!(" wrote about {title}. {text}"),
            Simplified => format!("发来关于{title}的消息：{text}"),
            Traditional => format!("傳來關於{title}的訊息：{text}"),
        });
        return notice;
    }
    if data["question"].is_string() {
        return question(a, &title, data, language, "").await;
    }
    if let Some(questions) = data["questions"].as_array() {
        let mut lines = Vec::new();
        for batch in questions.chunks(4) {
            let reads = batch.iter().map(|q| question(a, &title, q, language, ""));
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
        let who = sender(a, &data["assignee"], language).await;
        notice.speaker(a, &who, data["assignee"]["id"].as_str());
        let reason = quote(reason, language);
        notice.text.push_str(&match language {
            English => format!(" needs approval to continue {title}. {reason}"),
            Simplified => format!("需要获得批准才能继续处理{title}。{reason}"),
            Traditional => format!("需要獲得核准才能繼續處理{title}。{reason}"),
        });
        return notice;
    }
    if data["decision_needed"] == true {
        return match language {
            English => format!("{title} is waiting for a decision."),
            Simplified => format!("{title}正在等待决定。"),
            Traditional => format!("{title}正在等待決定。"),
        }
        .into();
    }
    match data["status"].as_str() {
        Some("completed" | "failed") if language != English => {
            let done = data["status"] == "completed";
            let workspace = quote(&a.info.name, language);
            let status = if done { "已完成" } else { "未能完成" };
            notice.text = match language {
                Simplified => format!("工作区{workspace}中的{title}{status}。"),
                Traditional => format!("工作區{workspace}中的{title}{status}。"),
                English => unreachable!(),
            };
            if let Some(text) = data[if done { "result" } else { "failure" }].as_str() {
                let who = sender(a, &data["assignee"], language).await;
                notice.speaker(a, &who, data["assignee"]["id"].as_str());
                let text = if !done {
                    worker::failure_text(text, language)
                } else if data["result_missing"] == true {
                    match language {
                        Simplified => "没有可显示的结果。",
                        Traditional => "沒有可顯示的結果。",
                        English => unreachable!(),
                    }
                } else {
                    text
                };
                notice
                    .text
                    .push_str(&format!("：{}", quote(text, language)));
            }
            notice
        }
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
                let who = sender(a, &data["assignee"], language).await;
                notice.text.push(' ');
                notice.speaker(a, &who, data["assignee"]["id"].as_str());
                notice
                    .text
                    .push_str(&format!(" reported {}", sentence(text)));
            }
            notice
        }
        Some("canceled") => match language {
            English => format!("{title} was canceled."),
            Simplified | Traditional => format!("{title}已取消。"),
        }
        .into(),
        Some("rejected") => match language {
            English => format!("{title} was rejected."),
            Simplified => format!("{title}已被拒绝。"),
            Traditional => format!("{title}已被拒絕。"),
        }
        .into(),
        _ if data["closed"] == true => match language {
            English => format!("{title} has ended."),
            Simplified => format!("{title}已结束。"),
            Traditional => format!("{title}已結束。"),
        }
        .into(),
        _ => match language {
            English => format!("There is an update about {title}."),
            Simplified | Traditional => format!("{title}有新消息。"),
        }
        .into(),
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
            Some(Party::Agent(_)) => agent(data["from"].as_str(), English),
            Some(Party::Member(_)) => "A workspace member".into(),
            None => "Someone in the workspace".into(),
        };
        notice.speaker(a, &who, id);
        notice
            .text
            .push_str(&format!(" answered your question{topic}. {}", quoted(text)));
        if data["previous_recipient"].is_string() || data["pass_note"].is_string() {
            movement(&mut notice.text, data, English);
        }
        return notice;
    }
    notice.text = if data["state"] == "canceled" {
        format!("Your question{topic} was canceled.")
    } else {
        format!("Your question{topic} was passed on.")
    };
    if reply.by.is_some()
        && let Some(why) = data["previous_recipient"].as_str()
    {
        let who = sender(a, &json!(reply.by), English).await;
        notice.text.push(' ');
        notice.speaker(a, &who, id);
        notice.text.push_str(&format!(" {why}."));
    }
    agent_note(&mut notice.text, data);
    notice
}

impl Update {
    pub(in crate::services::guild::requester) fn localized(&self) -> bool {
        matches!(self, Self::Work { .. })
    }

    #[cfg(test)]
    pub(in crate::services::guild::requester) async fn notice(
        &self,
        a: &Access,
        row: &Link,
        paused: bool,
    ) -> String {
        self.display(a, row, paused, English).await.text
    }

    pub(in crate::services::guild::requester) async fn display(
        &self,
        a: &Access,
        row: &Link,
        paused: bool,
        language: Language,
    ) -> Notice {
        let mut notice = if self.data().is_some_and(|data| !safe(&data.to_string()))
            || matches!(self, Self::Work {title, ..} if !safe(title))
        {
            withheld(language).to_owned().into()
        } else {
            match self {
                Self::Work { title, data } => work(a, title, data, language).await,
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
            let pause = match language {
                English => PAUSED,
                Simplified => "此聊天的工作区自动回复次数已达上限。请在这里发一条消息以继续。",
                Traditional => "此聊天的工作區自動回覆次數已達上限。請在這裡傳送一則訊息以繼續。",
            };
            format!("\n{pause}")
        } else {
            String::new()
        };
        notice.text.push_str(&suffix);
        if safe(&notice.text) {
            notice
        } else {
            format!("{}{suffix}", withheld(language)).into()
        }
    }
}
