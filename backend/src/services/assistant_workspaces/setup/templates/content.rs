//! Closed input for the portable part of a setup plan.
use super::*;
use crate::services::assistant_team_service as team;
use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Content {
    #[serde(default)]
    pub purpose: String,
    #[serde(default)]
    pub coordinating: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_starts: Option<Value>,
    pub plan: Diagram,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Diagram {
    pub(in crate::services::assistant_workspaces) name: String,
    pub(in crate::services::assistant_workspaces) key_prefix: String,
    pub(in crate::services::assistant_workspaces) coordinator: String,
    pub(in crate::services::assistant_workspaces) agents: Vec<Role>,
    pub(in crate::services::assistant_workspaces) departments: Vec<schema::Department>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Role {
    #[serde(rename = "ref")]
    pub reference: String,
    pub(in crate::services::assistant_workspaces) kind: schema::Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub title: String,
    pub job: String,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub needs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_wish: Option<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_refs: Vec<SkillRef>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SkillRef {
    pub name: String,
    pub id: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

impl Role {
    fn valid_refs(&self) -> bool {
        let mut ids = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        self.skill_refs.iter().all(|r| {
            self.skills.contains(&r.name)
                && names.insert(&r.name)
                && ids.insert(&r.id)
                && r.sha256.as_ref().is_none_or(|hash| {
                    hash.len() == 64
                        && hash
                            .bytes()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                })
                && crate::services::agent_skill_service::literal(&r.id, &r.version).is_ok()
        })
    }

    fn unbound(&self, coordinator: &str, bot: &str) -> Result<Value> {
        // Connected without a name or key is the legacy unbound shape.
        // The sealed diagram alone distinguishes optional vacancies.
        match self.kind {
            schema::Kind::Connected | schema::Kind::Specialist => {
                Ok(json!({"ref":self.reference,"job":self.job,"kind":"connected"}))
            }
            schema::Kind::Nyxbot if self.reference == coordinator => {
                Ok(json!({"ref":self.reference,"job":self.job,"kind":"nyxbot","id":bot}))
            }
            _ => Err(Error::Invalid),
        }
    }
}

impl Content {
    pub(super) fn builtin() -> Result<Self> {
        let mut source = engineering_team()?;
        let mut plan = source["plan"].take();
        for role in plan["agents"].as_array_mut().ok_or(Error::Unavailable)? {
            let fields = role.as_object_mut().ok_or(Error::Unavailable)?;
            fields.remove("program");
            let access = fields.remove("repository_access");
            role["title"] = role["ref"].clone();
            if let Some(access) = access {
                role["needs"] = if access == "edit" {
                    json!(["needs a computer", "writes code"])
                } else {
                    json!(["needs a computer", "reads only"])
                };
            }
        }
        serde_json::from_value(json!({"plan":plan,"purpose":"Develop and review software",
            "daily_starts":source["daily_starts"],"coordinating":source["coordinating"]}))
        .map_err(|_| Error::Unavailable)
    }

    /// `human` is set for text that a person wrote or already approved.
    pub(super) fn expand(&self, bot: &str, human: bool) -> Result<Plan> {
        let agents = self
            .plan
            .agents
            .iter()
            .map(|role| role.unbound(&self.plan.coordinator, bot))
            .collect::<Result<Vec<_>>>()?;
        let mut plan: Plan = serde_json::from_value(json!({
            "name":self.plan.name,"key_prefix":self.plan.key_prefix,"coordinator":self.plan.coordinator,
            "agents":agents,"departments":self.plan.departments
        })).map_err(|_| Error::Invalid)?;
        attach(&mut plan, self)?;
        plan.validate(human)?;
        Ok(plan)
    }

    pub(super) fn validate(&self, human: bool) -> Result<()> {
        let valid = if human {
            schema::valid_department_text
        } else {
            schema::visible_text
        };
        let strings = |items: &[String], max: usize| {
            items.len() <= 32 && items.iter().all(|s| !s.trim().is_empty() && valid(s, max))
        };
        if !valid(&self.purpose, 2000)
            || !strings(&self.coordinating, 2000)
            || self
                .daily_starts
                .as_ref()
                .is_some_and(|n| schema::starts(n).is_none())
            || self.plan.agents.iter().any(|a| {
                a.title.trim().is_empty()
                    || a.job.chars().count() > 240
                    || !valid(&a.title, 100)
                    || a.name
                        .as_ref()
                        .is_some_and(|s| s.trim().is_empty() || !valid(s, 32))
                    || !valid(&a.instructions, 20000)
                    || !strings(&a.needs, 240)
                    || !strings(&a.skills, 100)
                    || !a.valid_refs()
                    || a.model_wish.as_ref().is_some_and(|s| {
                        !matches!(
                            s.as_str(),
                            "strongest" | "fast" | "another family than the author"
                        )
                    })
            })
        {
            return Err(Error::Invalid);
        }
        self.expand(&Uuid::nil().to_string(), human)?;
        Ok(())
    }

    pub(super) fn review(self, human: bool) -> Result<(Value, Vec<Value>)> {
        let mut value = json!(self);
        if value.to_string().len() > 65536 {
            return Err(schema::issue("content", "too_large"));
        }
        if self.plan.agents.iter().any(|role| !role.valid_refs()) {
            return Err(Error::Invalid);
        }
        let mut findings = vec![];
        inspect(&mut value, "content", &mut findings)?;
        let mut clean: Self = serde_json::from_value(value).map_err(|_| Error::Invalid)?;
        clean.drop_redacted_refs();
        clean.validate(human)?;
        Ok((json!(clean), findings))
    }

    fn drop_redacted_refs(&mut self) {
        for role in &mut self.plan.agents {
            role.skill_refs.retain(|r| role.skills.contains(&r.name));
        }
    }
}

fn inspect(value: &mut Value, path: &str, findings: &mut Vec<Value>) -> Result<()> {
    static SUSPECT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)(?:[a-z][a-z0-9+.-]*://|(?:[a-z]:)?[~/\\]|[.]{1,2}/|[\w.-]+[/\\])[^\s,;]+",
            r"|[\w.+-]+@[\w.-]+|\b(?:[0-9]{1,3}\.){3}[0-9]{1,3}\b",
            r"|\b(?:[a-z]{2,12}_)?[a-z0-9_-]{20,}\b|\b[0-9]{8,}\b"
        ))
        .unwrap()
    });
    static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?i)\b(?:bearer\s+\S+|(?:password|token|secret|api[_-]?key)\s*[:=]\s*\S+|AKIA[A-Z0-9]{16}|eyJ[\w-]+\.[\w-]+\.[\w-]+)"
    ).unwrap()
    });
    match value {
        Value::String(s) => {
            if s.contains("#workspace-template=")
                || team::looks_secret(s)
                || team::workspace_credential(s).is_some()
                || CREDENTIAL.is_match(s)
            {
                findings.push(json!({"path":path,"kind":"credential","action":"remove"}));
                *s = "Removed".into();
            } else {
                for m in SUSPECT.find_iter(s) {
                    if findings.len() >= 256 {
                        return Err(Error::Invalid);
                    }
                    findings.push(json!({"path":path,"kind":"identifier","text":m.as_str(),
                        "start":m.start(),"end":m.end(),"choices":["remove","keep"]}));
                }
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter_mut().enumerate() {
                inspect(v, &format!("{path}[{i}]"), findings)?;
            }
        }
        Value::Object(fields) => {
            for (key, v) in fields.iter_mut() {
                if key == "skill_refs" {
                    continue;
                }
                inspect(v, &format!("{path}.{key}"), findings)?;
            }
        }
        _ => {}
    }
    Ok(())
}

// Offsets and paths come only from the server's review. Start at the end
// so deleting a later match cannot shift an earlier offset.
pub(super) fn decide(preview: &Value, keep: &[usize], remove: &[usize]) -> Result<Value> {
    let findings = preview["findings"].as_array().ok_or(Error::Changed)?;
    let mut choices = keep.to_vec();
    choices.extend_from_slice(remove);
    choices.sort_unstable();
    if choices.into_iter().ne(findings
        .iter()
        .enumerate()
        .filter_map(|(i, f)| (f["kind"] != "credential").then_some(i)))
    {
        return Err(Error::Invalid);
    }
    let mut value = preview["content"].clone();
    for (i, f) in findings.iter().enumerate().rev() {
        if !remove.contains(&i) {
            continue;
        }
        let path = f["path"]
            .as_str()
            .and_then(|s| s.strip_prefix("content."))
            .ok_or(Error::Changed)?;
        let mut field = &mut value;
        for key in path.split(['.', '[', ']']).filter(|k| !k.is_empty()) {
            field = if let Ok(index) = key.parse::<usize>() {
                field.get_mut(index)
            } else {
                field.get_mut(key)
            }
            .ok_or(Error::Changed)?;
        }
        let start = f["start"].as_u64().ok_or(Error::Changed)? as usize;
        let end = f["end"].as_u64().ok_or(Error::Changed)? as usize;
        let Value::String(text) = field else {
            return Err(Error::Changed);
        };
        if text.get(start..end) != f["text"].as_str() {
            return Err(Error::Changed);
        }
        text.replace_range(start..end, "Removed");
    }
    let mut decided: Content = serde_json::from_value(value).map_err(|_| Error::Invalid)?;
    decided.drop_redacted_refs();
    let (clean, checked) = decided.review(true)?;
    if checked.iter().map(|f| (&f["path"], &f["text"])).ne(findings
        .iter()
        .enumerate()
        .filter(|(i, _)| keep.contains(i))
        .map(|(_, f)| (&f["path"], &f["text"])))
    {
        return Err(Error::Changed);
    }
    Ok(clean)
}
