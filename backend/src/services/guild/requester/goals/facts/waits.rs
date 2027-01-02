use super::*;
use crate::services::guild::work_over;
use guild_client::contract::runtime::{AgentState, StartObstacle};

#[derive(Default)]
pub(super) struct Sources {
    pub stopped: bool,
    pub team: Option<Team>,
    pub agents: Option<Page<Agent>>,
    pub asks: Vec<Ask>,
    pub asks_complete: bool,
}

pub(super) struct Availability {
    pub offline: bool,
    unavailable: bool,
    last_seen_offline: Option<i64>,
}

fn assigned(item: &WorkItem) -> Option<&AgentId> {
    match &item.assignee {
        Some(Assignee::Agent(id)) => Some(id),
        _ => None,
    }
}

fn children(item: &WorkItem, row: &Value) -> bool {
    matches!(item.waiting_for, Some(WaitFor::Children { .. })) || row["waits_for_parts"] == true
}

fn bottom(start: usize, items: &[WorkItem], rows: &[Value]) -> usize {
    let mut i = start;
    let mut seen = HashSet::new();
    while seen.insert(i) {
        let parent = &items[i];
        let parts = children(parent, &rows[i]);
        let blocked = parent.holds.contains(&Hold::Blocked);
        let Some((next, _)) = items
            .iter()
            .enumerate()
            .filter(|(_, w)| {
                !work_over(w)
                    && ((parts && w.parent_id.as_ref() == Some(&parent.id))
                        || (blocked && parent.blocked_by.contains(&w.id)))
            })
            .min_by_key(|(_, w)| (w.created_at, w.id.as_str()))
        else {
            return i;
        };
        i = next;
    }
    start
}

fn scheduled(item: &WorkItem, now: i64) -> bool {
    item.status == Status::Queued && item.not_before.is_some_and(|t| t.0.as_millisecond() > now)
}

fn queue_order(item: &WorkItem) -> (u8, guild_client::contract::common::Timestamp, &str) {
    let rank = match item.priority {
        Priority::Urgent => 0,
        Priority::High => 1,
        Priority::Normal => 2,
        Priority::Low => 3,
    };
    (rank, item.created_at, item.id.as_str())
}

impl Sources {
    fn ask(&self, item: &WorkItem) -> Option<&Ask> {
        self.asks
            .iter()
            .filter(|a| a.state == AskState::Open && a.work_item_id.as_ref() == Some(&item.id))
            .min_by_key(|a| a.created_at)
    }

    fn holder(&self, item: &WorkItem) -> Option<&AgentId> {
        self.team
            .as_ref()?
            .agents
            .iter()
            .find(|agent| {
                agent
                    .works_on
                    .iter()
                    .flatten()
                    .any(|w| w.work_item_id == item.id)
            })
            .map(|agent| &agent.id)
    }

    pub(super) fn availability(&self, id: &AgentId) -> Availability {
        let member = self
            .team
            .as_ref()
            .filter(|t| !t.partial && t.next_cursor.is_none())
            .and_then(|t| t.agents.iter().find(|a| &a.id == id));
        let agent = self
            .agents
            .as_ref()
            .filter(|p| p.next_cursor.is_none())
            .and_then(|p| p.items.iter().find(|a| &a.id == id));
        let start = match member {
            Some(a) => a.may_start.as_ref(),
            None => agent.and_then(|a| a.may_start.as_ref()),
        };
        let offline = start.is_some_and(|s| s.obstacles.contains(&StartObstacle::Offline));
        let disabled = member.is_some_and(|a| !a.enabled)
            || agent.is_some_and(|a| !a.enabled || a.removed.is_some());
        let seen = member
            .and_then(|a| a.last_seen_at)
            .max(agent.and_then(|a| a.last_seen_at));
        Availability {
            offline,
            unavailable: disabled || offline,
            last_seen_offline: seen.filter(|_| offline).map(|t| t.0.as_millisecond()),
        }
    }

    fn stuck(
        &self,
        item: &WorkItem,
        row: &Value,
        items: &[WorkItem],
        complete: &[Status],
        snapshot: bool,
        now: i64,
    ) -> Option<&'static str> {
        if !complete.contains(&item.status) || !self.asks_complete || !row["local_wait"].is_null() {
            return None;
        }
        let running = (item.status == Status::Working && !children(item, row))
            || row["local_working"] == true;
        if running
            && row["service_wait"]["since"]
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .is_some_and(|t| now - t.timestamp_millis() > 3_600_000)
        {
            return Some("service_wait");
        }
        let full_team = self
            .team
            .as_ref()
            .filter(|t| !t.partial && t.next_cursor.is_none());
        if running {
            full_team?;
            let holder = self.holder(item)?;
            return self
                .availability(holder)
                .last_seen_offline
                .filter(|t| now - t >= 3_600_000)
                .map(|_| "holder_offline");
        }
        if snapshot
            && item.status == Status::Waiting
            && children(item, row)
            && self.ask(item).is_none()
            && row["service_wait"].is_null()
            && item.holds.is_empty()
            && item.not_before.is_none()
            && matches!(item.waiting_for, None | Some(WaitFor::Children { .. }))
            && now - item.updated_at.0.as_millisecond() > 300_000
            && !items
                .iter()
                .any(|w| w.parent_id.as_ref() == Some(&item.id) && !work_over(w))
        {
            return Some("no_open_parts");
        }
        if item.status != Status::Queued
            || scheduled(item, now)
            || item.waiting_for.is_some()
            || self.ask(item).is_some()
            || item.holds.iter().any(|h| *h != Hold::Capacity)
        {
            return None;
        }
        match &item.assignee {
            Some(Assignee::Agent(id)) if self.availability(id).unavailable => {
                Some("agent_unavailable")
            }
            Some(Assignee::Department { id, role: None }) => {
                let team = full_team?;
                let department = team.departments.iter().find(|d| d.id == *id)?;
                (!department.person
                    && department.roles.is_empty()
                    && team.agents.iter().all(|a| {
                        usize::try_from(a.department_count).ok() == Some(a.department_ids.len())
                            && (!a.department_ids.contains(id)
                                || self.availability(&a.id).unavailable)
                    }))
                .then_some("department_unavailable")
            }
            _ => None,
        }
    }

    pub(super) fn annotate(
        &self,
        page: &mut Value,
        items: &[WorkItem],
        complete: &[Status],
        same_position: bool,
        unranked: &HashSet<AgentId>,
        visible: std::ops::Range<usize>,
    ) {
        let now = chrono::Utc::now().timestamp_millis();
        let snapshot = same_position && complete == OPEN;
        let mut stuck_keys = vec![];
        let rows = page["items"].as_array_mut().unwrap();
        for (i, item) in items.iter().enumerate() {
            if work_over(item) {
                continue;
            }
            let stuck = self.stuck(item, &rows[i], items, complete, snapshot, now);
            if stuck.is_some() {
                stuck_keys.push(text(&item.key, 80));
            }
            if !visible.contains(&i) {
                continue;
            }
            let j = if snapshot { bottom(i, items, rows) } else { i };
            let source = &items[j];
            let row = &rows[j];
            let cause = if i == j {
                stuck
            } else {
                self.stuck(source, row, items, complete, snapshot, now)
            };
            let ask = self.ask(source).filter(|_| cause != Some("service_wait"));
            let service = row["service_wait"]["since"].as_str();
            let reason = if ask.is_some() {
                "answer"
            } else if service.is_some() {
                "service"
            } else if scheduled(source, now) {
                "scheduled"
            } else if children(source, row) {
                "children"
            } else if let Some(wait) = &source.waiting_for {
                match wait {
                    WaitFor::Asks { .. } => "asks",
                    WaitFor::Authorization { .. } => "authorization",
                    WaitFor::Decision { .. } => "decision",
                    WaitFor::Time { .. } => "time",
                    _ => "unknown",
                }
            } else if source.holds.contains(&Hold::Blocked) {
                "blocked"
            } else if source.holds.contains(&Hold::NotBefore) {
                "scheduled"
            } else {
                row["holds"][0]
                    .as_str()
                    .or_else(|| row["status"].as_str())
                    .unwrap_or("unknown")
            };
            let group = if stuck.is_some() {
                "stuck"
            } else if i != j {
                "work"
            } else if matches!(reason, "time" | "scheduled") {
                "time"
            } else if matches!(
                reason,
                "answer" | "asks" | "authorization" | "decision" | "in_review" | "unrouted"
            ) {
                "people"
            } else {
                "work"
            };
            let mut wait = json!({"group":group,"reason":reason,"stuck":stuck});
            if stuck == Some("holder_offline")
                && let Some(holder) = self.holder(item)
            {
                wait["last_seen_at"] = json!(
                    self.availability(holder)
                        .last_seen_offline
                        .and_then(chrono::DateTime::from_timestamp_millis)
                );
            }
            if let Some(ask) = ask {
                if j != i {
                    wait["needs"] = json!(if matches!(ask.to, Party::Agent(_)) {
                        "agent"
                    } else {
                        "person"
                    });
                }
                wait["since"] = json!(ask.created_at);
                wait["basis"] = json!("ask");
            } else if let Some(since) = service {
                wait["since"] = json!(since);
                wait["basis"] = json!("service");
            } else if matches!(item.status, Status::Queued | Status::Waiting) {
                wait["since"] = json!(item.updated_at);
                wait["basis"] = json!(if item.status == Status::Queued {
                    "queue"
                } else {
                    "minimum"
                });
            }
            if j != i {
                wait["waiting_on"] = json!(text(&source.key, 80));
                if let Some(cause) = cause {
                    wait["waiting_on_stuck"] = json!(cause);
                }
            }
            if scheduled(source, now) {
                wait["until"] = json!(source.not_before);
            } else if let Some(WaitFor::Time { until }) = &source.waiting_for {
                wait["until"] = json!(until);
            }
            if let Some(agent) = self.holder(source).or_else(|| assigned(source))
                && let Some(member) = self
                    .team
                    .as_ref()
                    .and_then(|t| t.agents.iter().find(|a| &a.id == agent))
            {
                if j != i || reason == "capacity" {
                    wait["agent"] = json!(text(&member.name, 80));
                }
                if reason == "capacity"
                    && cause.is_none()
                    && member.state == AgentState::Active
                    && member.enabled
                    && let Some(work) = member
                        .works_on
                        .iter()
                        .flatten()
                        .find(|w| w.work_item_id != source.id)
                {
                    wait["busy"] = json!(text(&work.key, 80));
                }
            }
            if complete.contains(&Status::Queued)
                && wait["busy"].is_string()
                && source.status == Status::Queued
                && source.holds == [Hold::Capacity]
                && assigned(source).is_some_and(|id| !unranked.contains(id))
            {
                let ahead = items
                    .iter()
                    .filter(|w| {
                        w.status == Status::Queued
                            && w.holds == [Hold::Capacity]
                            && assigned(w) == assigned(source)
                            && !work_over(w)
                            && queue_order(w) < queue_order(source)
                    })
                    .count();
                wait["position"] = json!(ahead + 1);
            }
            let can_assign = !self.stopped
                && item.status != Status::InReview
                && item.contract.is_none()
                && item.step.as_ref().is_none_or(|step| {
                    stuck.is_none() && matches!(json!(step.kind).as_str(), Some("work" | "review"))
                });
            if can_assign
                && (stuck.is_some()
                    || operations::continuation(
                        item.status,
                        matches!(item.waiting_for, Some(WaitFor::Time { .. })),
                        item.paused_run_id.as_ref(),
                        item.not_before,
                        now,
                    )
                    .is_some())
            {
                wait["action"] = json!(if stuck.is_some() {
                    "assign"
                } else {
                    "continue_now"
                });
                wait["by"] = json!(["originator", "leader", "admin"]);
            }
            rows[i]["wait"] = wait;
        }
        rows.truncate(visible.end);
        rows.drain(..visible.start);
        page["stuck_keys"] = json!(stuck_keys);
    }
}
