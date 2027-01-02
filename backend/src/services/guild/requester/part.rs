use super::*;
use access::Access;
use create::{ancestry, predecessor};
use guild_client::contract::{
    common::{Limits, Timestamp},
    ids::{DepartmentId, WorkItemId},
};

pub(super) const FIELDS: &[&str] = &[
    "agent_id",
    "department_id",
    "checks",
    "predecessor",
    "predecessors",
    "copy_input",
    "not_before",
    "due_at",
    "max_attempts",
    "max_returns",
];

pub(super) struct Sibling {
    pub id: WorkItemId,
    pub key: String,
    pub active: bool,
}

pub(crate) struct Part {
    pub(super) department: Option<DepartmentId>,
    pub(super) checks: Option<Sibling>,
    pub(super) predecessors: Vec<Sibling>,
    pub(super) input: Option<Value>,
    pub(super) not_before: Option<Timestamp>,
    pub(super) due_at: Option<Timestamp>,
    pub(super) limits: Limits,
}

fn date(args: &Value, field: &str) -> AppResult<Option<Timestamp>> {
    let Some(value) = args.get(field) else {
        return Ok(None);
    };
    let time: Timestamp = serde_json::from_value(value.clone()).map_err(|_| {
        AppError::ValidationError(format!(
            "Set {field} to an RFC 3339 time with Z or a UTC offset."
        ))
    })?;
    if time.0.as_millisecond() <= Utc::now().timestamp_millis() {
        return Err(AppError::ValidationError(format!(
            "Set {field} to a future time."
        )));
    }
    Ok(Some(time))
}

impl Part {
    pub(super) async fn prepare(
        access: &Access,
        run: &Run,
        target: &AgentId,
        args: &Value,
    ) -> AppResult<Self> {
        let not_before = date(args, "not_before")?;
        let due_at = date(args, "due_at")?;
        if let (Some(start), Some(end)) = (not_before, due_at)
            && end < start
        {
            return Err(AppError::ValidationError(
                "Set due_at at or after not_before.".into(),
            ));
        }
        let department = args
            .get("department_id")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| invalid())?;
        let limit = |field: &str| {
            args.get(field)
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|_| invalid())
        };
        let limits = Limits {
            max_attempts: limit("max_attempts")?,
            max_returns: limit("max_returns")?,
            ..Default::default()
        };
        let keys = match (args.get("predecessor"), args.get("predecessors")) {
            (None, None) => &[][..],
            (Some(key), None) => std::slice::from_ref(key),
            (None, Some(Value::Array(keys))) if (1..=5).contains(&keys.len()) => keys.as_slice(),
            _ => {
                return Err(AppError::ValidationError(
                    "Use predecessor for one part or predecessors for one to five parts.".into(),
                ));
            }
        };
        let copy = args["copy_input"] == true;
        let mut input = None;
        if copy
            || limits.max_attempts.is_some()
            || limits.max_returns.is_some()
            || !keys.is_empty()
            || args.get("checks").is_some()
        {
            let parent =
                Box::pin(ancestry(access, run, target.as_str(), None, Some(&limits))).await?;
            if copy {
                let value = parent.input.ok_or_else(|| {
                    AppError::ValidationError(
                        "This assignment has no structured input to copy.".into(),
                    )
                })?;
                if team::workspace_credential(&value.to_string()).is_some() {
                    return Err(AppError::ValidationError(
                        "The assignment input may contain credentials. Do not share it.".into(),
                    ));
                }
                input = Some(value);
            }
        }
        let resolve = async |value: &Value| {
            let key = crate::services::assistant_workspaces::operations::Search::normalized(
                value.as_str().ok_or_else(invalid)?,
            );
            Box::pin(predecessor(access, run, &key)).await
        };
        let checks = match args.get("checks") {
            Some(value) => Some(resolve(value).await?),
            None => None,
        };
        let mut predecessors: Vec<Sibling> = Vec::new();
        for value in keys {
            let part = resolve(value).await?;
            if predecessors.iter().any(|other| other.id == part.id) {
                return Err(AppError::ValidationError(
                    "Choose each predecessor only once.".into(),
                ));
            }
            predecessors.push(part);
        }
        Ok(Self {
            department,
            checks,
            predecessors,
            input,
            not_before,
            due_at,
            limits,
        })
    }

    pub(super) fn beyond_wait(&self) -> bool {
        self.not_before.is_some_and(|time| {
            time.0.as_millisecond() > (Utc::now() + limits::CHILD_WAIT).timestamp_millis()
        })
    }

    pub(super) async fn describe(
        &self,
        access: &Access,
        target: &AgentId,
        summary: &mut String,
    ) -> AppResult<()> {
        if let Some(id) = &self.department {
            let department = Box::pin(access.department(id, target)).await?;
            summary.push_str(&format!(" The department is {department}."));
        }
        if self.input.is_some() {
            summary.push_str(" Copy this assignment's structured input.");
        }
        if let Some(time) = self.not_before {
            summary.push_str(&format!(" Earliest start: {}.", time.0));
        }
        if let Some(time) = self.due_at {
            summary.push_str(&format!(" Deadline: {}.", time.0));
        }
        if let Some(n) = self.limits.max_attempts {
            summary.push_str(&format!(" Attempts: {n}."));
        }
        if let Some(n) = self.limits.max_returns {
            summary.push_str(&format!(" Returns: {n}."));
        }
        if let Some(part) = &self.checks {
            let key = goals::facts::text(&part.key, 100);
            summary.push_str(&format!(" It checks the result of {key}."));
        }
        if !self.predecessors.is_empty() {
            let keys = self
                .predecessors
                .iter()
                .map(|part| goals::facts::text(&part.key, 100))
                .collect::<Vec<_>>();
            summary.push_str(&format!(
                " Wait for the successful result of {}.",
                keys.join(", ")
            ));
        }
        Ok(())
    }
}
