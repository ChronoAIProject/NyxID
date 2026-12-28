//! A person owns both sides of the setup. Only the workspace service
//! handles deliveries, keeps issue state and authenticates webhook events.
use super::*;
use crate::{
    models::workspace_github_hook::{COLLECTION_NAME, Receipt},
    services::{
        coordination_service::{LeaseStore, cluster_lease_runtime},
        erasure_admission, feature_flag_service as flags,
    },
};
use bson::doc;
use futures::TryStreamExt;
use guild_client::contract::trigger::{
    GithubAuthor, GithubEvent, GithubIssues, GithubOthers, WorkTemplate,
};
use provider::Hooks;
use zeroize::Zeroizing;

pub(crate) mod provider;

pub(super) async fn enabled(state: &AppState, user: &str) -> Result<bool> {
    Ok(flags::personal_flag_enabled(&state.db, user, flags::ASSISTANT_GUILD_FLAG_KEY).await?)
}
pub(super) async fn require(state: &AppState, user: &str) -> Result<()> {
    if enabled(state, user).await? {
        Ok(())
    } else {
        Err(Error::Refused)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Source {
    repository: String,
    label: Option<String>,
    authors: Vec<GithubAuthor>,
    #[serde(default)]
    others: GithubOthers,
}

fn repository(repo: &str) -> Result<&str> {
    let (owner, name) = repo.split_once('/').ok_or(Error::Invalid)?;
    let safe = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
    if !(1..=39).contains(&owner.len())
        || !owner.bytes().all(safe)
        || !(1..=100).contains(&name.len())
        || matches!(name, "." | "..")
        || !name.bytes().all(|b| safe(b) || b == b'.')
        || team::looks_secret(repo)
    {
        return Err(Error::Invalid);
    }
    Ok(repo)
}

impl Source {
    fn build(&self) -> Result<GithubIssues> {
        if self.others == GithubOthers::Unknown
            || self.authors.len() > 3
            || self
                .authors
                .iter()
                .enumerate()
                .any(|(i, a)| *a == GithubAuthor::Unknown || self.authors[..i].contains(a))
        {
            return Err(Error::Invalid);
        }
        let mut events = vec![GithubEvent::IssueOpened, GithubEvent::IssueReopened];
        let label = self.label.clone().map(|s| safe(s, 100, true)).transpose()?;
        if label.is_some() {
            events.push(GithubEvent::IssueLabeled);
        }
        Ok(GithubIssues {
            repository: repository(&self.repository)?.to_owned(),
            events,
            label,
            authors: GithubAuthor::trusted()
                .into_iter()
                .filter(|a| self.authors.contains(a))
                .collect(),
            others: self.others,
        })
    }
}

pub(super) fn prepare(
    cmd: &Command,
    old: Option<&Schedule>,
    body: &mut Value,
    preview: &mut Value,
) -> Result<()> {
    if cmd.cron.is_some()
        || cmd.time_zone.is_some()
        || cmd.missed.is_some()
        || cmd.overlap.is_some()
    {
        return Err(Error::Invalid);
    }
    let existing = match old.map(|s| &s.source) {
        Some(TriggerSource::Github(g)) => {
            repository(&g.repository)?;
            Some(g)
        }
        None => None,
        _ => return Err(Error::Invalid),
    };
    if let Some(source) = &cmd.github {
        if !matches!(cmd.action, Op::Create | Op::Edit) {
            return Err(Error::Invalid);
        }
        let mut source = source.build()?;
        // Preserve any narrower event selection made outside this page.
        if let Some(old) = existing {
            source.events.clone_from(&old.events);
            if old.label.is_none() && source.label.is_some() {
                source.events.push(GithubEvent::IssueLabeled);
            } else if source.label.is_none() {
                source.events.retain(|e| *e != GithubEvent::IssueLabeled);
            }
            if source.events.is_empty() || source.events.contains(&GithubEvent::Unknown) {
                return Err(Error::Invalid);
            }
        }
        // Changing repositories would leave an active sender at the old address.
        if existing.is_some_and(|s| !s.repository.eq_ignore_ascii_case(&source.repository)) {
            return Err(Error::Invalid);
        }
        preview["github"] = value(&source)?;
        body["source"] = value(TriggerSource::Github(source))?;
    }
    Ok(())
}

pub(super) async fn send(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    key: Uuid,
    prepared: Prepared,
    hook: Hook,
) -> Result<Value> {
    let repo = repository(
        prepared.preview["github"]["repository"]
            .as_str()
            .ok_or(Error::Invalid)?,
    )?;
    let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
    let scope = canonical_digest(&json!([config.base, ws, repo.to_ascii_lowercase()]));
    let hooks = Hooks::open(state, person, repo, &hook).await?;
    let runtime = cluster_lease_runtime();
    let name = format!("workspace-github-{scope}");
    let lease = runtime
        .acquire(&state.db, &name)
        .await?
        .ok_or(Error::Busy)?;
    let setup = Setup {
        state,
        person,
        ws,
        key,
        hooks,
        scope,
        base: &config.base,
    };
    let result = runtime
        .run_while_renewed(
            &state.db,
            &lease,
            tokio::time::timeout(Duration::from_secs(45), Box::pin(setup.apply(&prepared))),
        )
        .await;
    let _ = LeaseStore::release(&state.db, &lease).await;
    result
        .and_then(|r| r.ok())
        .unwrap_or(Err(Error::Unavailable))
}

struct Setup<'a> {
    state: &'a AppState,
    person: Person,
    ws: &'a WorkspaceId,
    base: &'a str,
    key: Uuid,
    hooks: Hooks<'a>,
    scope: String,
}

#[derive(Deserialize)]
struct Issued {
    secret: Zeroizing<String>,
}
#[derive(Deserialize)]
struct Created {
    trigger: Schedule,
    signing_secret: Issued,
}

impl Setup<'_> {
    fn url(&self, id: &TriggerId) -> String {
        format!("{}/v1/hooks/{}", self.base, id.as_str())
    }

    fn request(&self, op: &'static str, id: Option<&TriggerId>) -> Result<Call> {
        call(self.state, op, Some(self.ws), id.map(Resource::Trigger))
    }

    async fn get(&self, id: &TriggerId) -> Result<Schedule> {
        let row: Schedule = parse(
            &self
                .request("getTrigger", Some(id))?
                .send(self.state, self.person)
                .await?,
        )?;
        if &row.id != id {
            return Err(Error::Changed);
        }
        Ok(row)
    }

    // A retry can arrive after the first browser key is lost. Read all pages
    // (200 triggers maximum) before creating. Do not silently take over a
    // different rule, a paused one, or another person's trigger.
    async fn existing(&self, p: &Prepared) -> Result<Option<Schedule>> {
        let mut cursor = None;
        let mut found = None;
        let expected: TriggerSource = parse_value(&p.body["source"])?;
        let TriggerSource::Github(ref wanted) = expected else {
            return Err(Error::Invalid);
        };
        let edit = p.command.id.as_ref();
        for _ in 0..20 {
            let mut list = self.request("listTriggers", None)?;
            list.request = list.request.query(&[("limit", 10)]);
            if let Some(c) = &cursor {
                list.request = list.request.query(&[("cursor", c)]);
            }
            let page: Page<Schedule> = parse(&list.send(self.state, self.person).await?)?;
            map::check_page(
                page.items.len(),
                page.next_cursor.as_deref(),
                cursor.as_deref(),
            )?;
            for row in page.items {
                let TriggerSource::Github(g) = &row.source else {
                    continue;
                };
                if Some(&row.id) == edit
                    || !g.repository.eq_ignore_ascii_case(&wanted.repository)
                    || g.label.as_ref().map(|l| l.to_lowercase())
                        != wanted.label.as_ref().map(|l| l.to_lowercase())
                {
                    continue;
                }
                if edit.is_some()
                    || found.is_some()
                    || row.originator.as_str() != p.preview["member"]
                    || !row.enabled
                    || row.source != expected
                    || row.name != p.body["name"]
                    || parse_value::<WorkTemplate>(&row.template)?
                        != parse_value(&p.body["template"])?
                {
                    return Err(Error::Reason(StatusCode::CONFLICT, "github_exists"));
                }
                found = Some(row);
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(found);
            }
        }
        Err(Error::Unavailable)
    }

    async fn save(&self, p: &Prepared) -> Result<(Schedule, Option<Issued>)> {
        if p.command.action == Op::Create {
            if let Some(existing) = self.existing(p).await? {
                return Ok((existing, None));
            }
            let mut create = self.request("createTrigger", None)?;
            create.request = create
                .request
                .header("Idempotency-Key", self.key.to_string())
                .json(&p.body);
            let bytes = Zeroizing::new(create.send(self.state, self.person).await?);
            let created: Created = parse(&bytes)?;
            if created.trigger.originator.as_str() != p.preview["member"]
                || value(&created.trigger.source)? != p.body["source"]
            {
                return Err(Error::Changed);
            }
            return Ok((created.trigger, Some(created.signing_secret)));
        }
        let id = p.command.id.as_ref().ok_or(Error::Invalid)?;
        let old = self.get(id).await?;
        if Some(old.revision) != p.command.revision
            || old.fields()?["github"] != p.preview["github"] && p.command.action != Op::Edit
        {
            return Err(Error::Changed);
        }
        if p.command.action == Op::Edit && p.body.get("source").is_some() {
            self.existing(p).await?;
        }
        if matches!(p.command.action, Op::Repair | Op::Delete) {
            return Ok((old, None));
        }
        let mut patch = self
            .request("updateTrigger", Some(id))?
            .at_revision(old.revision)?;
        patch.request = patch
            .request
            .header("Idempotency-Key", self.key.to_string())
            .json(&p.body);
        let saved: Schedule = parse(&patch.send(self.state, self.person).await?)?;
        if &saved.id != id
            || saved.originator != old.originator
            || saved.fields()?["github"] != p.preview["github"]
        {
            return Err(Error::Changed);
        }
        Ok((saved, None))
    }

    fn filter(&self) -> bson::Document {
        doc! {"user_id":self.person.user.to_string(),"scope":&self.scope}
    }

    fn receipts(&self) -> mongodb::Collection<Receipt> {
        self.state.db.collection(COLLECTION_NAME)
    }

    async fn remember(&self, id: &TriggerId) -> Result<Option<String>> {
        let owner = self.person.user.to_string();
        let mut tx = erasure_admission::begin_write(&self.state.db, &owner).await?;
        let mut key = self.filter();
        key.insert("trigger_id", id.as_str());
        let prior = self
            .receipts()
            .find_one_and_update(
                key,
                doc! {"$setOnInsert":{"_id":Uuid::new_v4().to_string(),
                "workspace_id":self.ws.as_str(),"created_at":bson::DateTime::now()}},
            )
            .upsert(true)
            .session(&mut tx)
            .await?;
        tx.commit_transaction().await?;
        Ok(prior.and_then(|receipt| receipt.manual_key))
    }

    // Removing a hook requires an exact owner receipt AND an authoritative
    // missing lookup in this same deployment. Never sweep by URL prefix.
    async fn orphans(&self, hooks: &[provider::Webhook], current: &TriggerId) -> Result<()> {
        let mut rows = self.receipts().find(self.filter()).await?;
        while let Some(row) = rows.try_next().await? {
            let id: TriggerId = row.trigger_id.try_into().map_err(|_| Error::Unavailable)?;
            if &id == current {
                continue;
            }
            let url = self.url(&id);
            match self.get(&id).await {
                Ok(_) => continue,
                Err(Error::Missing) => {}
                Err(e) => return Err(e),
            }
            for hook in hooks.iter().filter(|h| h.matches(&url)) {
                self.hooks.remove(hook).await?;
            }
            self.receipts().delete_one(doc! {"_id":row.id}).await?;
        }
        Ok(())
    }

    async fn issue(&self, id: &TriggerId, issued: Option<Issued>) -> Result<Issued> {
        let issued = if let Some(secret) = issued {
            secret
        } else {
            let mut rotate = self.request("rotateTriggerSecret", Some(id))?;
            rotate.request = rotate
                .request
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .json(&json!({"overlap_seconds":0}));
            let bytes = Zeroizing::new(rotate.send(self.state, self.person).await?);
            parse(&bytes)?
        };
        if !issued
            .secret
            .strip_prefix("whsec_")
            .and_then(|s| s.strip_suffix('='))
            .is_some_and(|s| {
                s.len() == 43
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
            })
        {
            return Err(Error::Unavailable);
        }
        Ok(issued)
    }

    async fn manual(
        &self,
        row: &Schedule,
        issued: Option<Issued>,
        mut reply: Value,
    ) -> Result<Value> {
        let mut filter = self.filter();
        filter.insert("trigger_id", row.id.as_str());
        let key = self.key.to_string();
        filter.insert("manual_key", doc! {"$ne":&key});
        let claimed = self
            .receipts()
            .update_one(filter, doc! {"$set":{"manual_key":key}})
            .await?;
        if claimed.modified_count != 1 {
            return Err(Error::Changed);
        }
        let value = self.issue(&row.id, issued).await?;
        self.person.check(self.state).await?;
        require(self.state, &self.person.user.to_string()).await?;
        reply["manual"] = json!({"url":self.url(&row.id),"secret":value.secret.as_str()});
        Ok(reply)
    }

    async fn apply(&self, p: &Prepared) -> Result<Value> {
        // A prior click may have completed while the review was on screen.
        require(self.state, &self.person.user.to_string()).await?;
        let (row, issued) = self.save(p).await?;
        let current = self.get(&row.id).await?;
        if current.revision != row.revision
            || current.originator != row.originator
            || current.enabled != row.enabled
            || current.fields()?["github"] != p.preview["github"]
            || current.name != p.preview["name"]
            || current.template != row.template
            || (p.command.action == Op::Create && !current.enabled)
            || (p.body.get("template").is_some()
                && parse_value::<WorkTemplate>(&current.template)?
                    != parse_value(&p.body["template"])?)
        {
            return Err(Error::Changed);
        }
        let id = &row.id;
        let url = self.url(id);
        let reply = json!({"id":id,"revision":row.revision,"enabled":row.enabled});
        let install = row.enabled && p.command.action != Op::Delete;
        let last_manual = if install {
            self.remember(id).await?
        } else {
            None
        };
        let replace = matches!(p.command.action, Op::Repair | Op::Resume);
        let replay = last_manual
            .as_ref()
            .is_some_and(|key| *key == self.key.to_string());
        let hooks = match self.hooks.list().await {
            Ok(h) => h,
            Err(e) if provider::missing_right(&e) && install => {
                // A connection without read access cannot tell whether an
                // earlier setup is live. Never invalidate it on a retry or edit.
                if replay || (issued.is_none() && !replace) {
                    return Err(e);
                }
                return self.manual(&row, issued, reply).await;
            }
            Err(e) => return Err(e),
        };
        if p.command.action == Op::Create {
            self.orphans(&hooks, id).await?;
        }
        let mut present = false;
        for hook in hooks.iter().filter(|h| h.matches(&url)) {
            if install && !present && hook.ready() {
                present = true;
            } else {
                self.hooks.remove(hook).await?;
            }
        }
        if p.command.action == Op::Delete {
            self.request("deleteTrigger", Some(id))?
                .send(self.state, self.person)
                .await?;
            self.receipts()
                .delete_many(doc! {"trigger_id":id.as_str(),"scope":&self.scope})
                .await?;
            return Ok(json!({"deleted":true}));
        }
        if install && !present {
            if replay || (last_manual.is_some() && !replace) {
                return Err(Error::Changed);
            }
            let value = self.issue(id, issued).await?;
            if let Err(e) = self.hooks.install(&url, &value.secret).await {
                if provider::missing_right(&e) {
                    return self.manual(&row, Some(value), reply).await;
                }
                return Err(e);
            }
        }
        Ok(reply)
    }
}

fn parse_value<T: DeserializeOwned>(value: &Value) -> Result<T> {
    serde_json::from_value(value.clone()).map_err(|_| Error::Invalid)
}
