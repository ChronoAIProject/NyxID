use super::*;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};

#[test]
fn catalog_excludes_full_names_reserved_for_direct_calls() {
    let service = |slug: &str, name: &str| McpToolService {
        workspace_destinations_pending: false,
        service_id: slug.into(),
        service_name: slug.into(),
        service_slug: slug.into(),
        description: None,
        service_category: "connection".into(),
        endpoints: vec![McpToolEndpoint {
            name: name.into(),
            ..Default::default()
        }],
        durable_endpoint_metadata: Default::default(),
        source: McpToolSource::Platform {
            downstream_service_id: slug.into(),
        },
        executable: true,
        is_generic_proxy: false,
        invalid_openapi_contract: false,
        recommended_skills: vec![],
        recommended_skill_refs: None,
        skills_revision: None,
        proxy_operation_policy: None,
    };
    let services = [
        service("nyx__desk", "list"),
        service("nyxid__desk", "list"),
        service("nyx_", "list"),
        service("nyx", "list"),
        service("nyxid", "list"),
        service("nyxes", "nyx__list"),
    ];
    let names = catalog(&services).unwrap();
    for s in &services {
        let name = format!("{}__{}", s.service_slug, s.endpoints[0].name);
        assert_eq!(
            names.signature(&name, &json!({}), None).is_some(),
            s.service_slug == "nyxes"
        );
    }
}

// The adapter obtains the stored body before returning completed_receipt.
// Use the actual journal and receipt projection with a deterministic read cost.
struct Readback<'a> {
    state: &'a AppState,
    time: AtomicU64,
    calls: AtomicUsize,
}

impl runner::Clock for Readback<'_> {
    fn now_ms(&self) -> u64 {
        self.time.load(SeqCst)
    }
}

#[async_trait::async_trait]
impl Tools<mcp_programs::Lease> for Readback<'_> {
    async fn live(&self) -> runner::Result<()> {
        Ok(())
    }
    async fn admit_call(&self) -> runner::Result<()> {
        Ok(())
    }
    async fn prepare(&self, request: &program_engine::Request) -> runner::Result<Binding> {
        Ok(Binding {
            connection: "desk".into(),
            destination: "desk".into(),
            operation: request.name.clone(),
            generations: Value::Null,
            read: request.n == 1,
        })
    }
    async fn call(
        &self,
        _: &mcp_programs::Lease,
        p: &runner::Prepared,
        _: runner::ActiveTime,
    ) -> Reply {
        self.calls.fetch_add(1, SeqCst);
        if p.request.n == 1 {
            self.time
                .store(runner::limits::DEFAULT.active_ms - 2_000, SeqCst);
            Reply::Wait(runner::Pending {
                reference: "approval".into(),
                reason: runner::Reason::ApprovalRequired,
                background: true,
                assistant_proposal: false,
                expires_ms: runner::Clock::now_ms(&runner::SystemClock) + 60_000,
            })
        } else {
            Reply::Known(Ok(program_engine::Data::parse(b"2").unwrap()))
        }
    }
    async fn decision(&self, _: &runner::Pending) -> runner::Result<runner::Resolution<'_>> {
        self.time.fetch_add(3_000, SeqCst);
        Ok(completed_receipt(
            self.state,
            Box::new(McpAuthContext::user("owner".into(), AuthMethod::ApiKey)),
            ProgramReceipt::Restricted,
            Some(200),
            false,
        ))
    }
}

#[tokio::test]
async fn completed_receipt_readback_exhausts_time_and_repeats_the_numbered_error() {
    use crate::test_utils::{connect_transaction_test_database, test_app_state};
    let db = connect_transaction_test_database("program_receipt_timeout").await;
    mcp_programs::ensure_indexes(&db).await.unwrap();
    let state = test_app_state(db);
    let store = mcp_programs::Store::new(&state);
    let journal = mcp_programs::RunJournal {
        caller: store.caller("owner", "tenant", "actor", "principal", "credential"),
        store,
        authority: json!({}),
        audience: Audience::Chat,
    };
    let tools = Readback {
        state: &state,
        time: AtomicU64::new(0),
        calls: AtomicUsize::new(0),
    };
    let runner = runner::run::Runner {
        journal: &journal,
        tools: &tools,
        clock: &tools,
        audience: Audience::Chat,
    };
    let execute = |run: Option<&str>| {
        let mut args =
            json!({"code":"try { await nyx.desk.read({}) } catch {} return nyx.desk.edit({})"});
        if let Some(id) = run {
            args["run"] = json!(id);
        }
        runner.execute(
            runner::run::parse(&args).ok().unwrap(),
            host(runner::Catalog::new([
                "desk__read".into(),
                "desk__edit".into(),
            ]))
            .unwrap(),
        )
    };
    let wait: Value = serde_json::from_str(&execute(None).await.text).unwrap();
    assert_eq!(wait["status"], "waiting", "{wait}");
    let mut expected: Value =
        serde_json::from_str(&execute(wait["run"].as_str()).await.text).unwrap();
    assert_eq!(expected["error"], "time_limit", "{expected}");
    assert_eq!(expected["run"], wait["run"]);
    assert_eq!(expected["call"], 1);
    assert_eq!(expected["changes"], 0);
    assert_eq!(expected["repeated"], false);
    assert_eq!(expected["calls"], 1);
    assert!(expected["fuel"].is_u64());
    // A run can finish just before its identifier expires. Its delivery
    // window still starts at the terminal commit.
    let runs = state
        .db
        .collection::<bson::Document>(crate::models::mcp_program_run::RUNS);
    let filter = doc! {"_id":wait["run"].as_str().unwrap()};
    runs.update_one(filter.clone(), vec![doc! {"$set":{"expires_at":"$$NOW"}}])
        .await
        .unwrap();
    expected["repeated"] = json!(true);
    for id in [wait["run"].as_str(), None] {
        let repeated: Value = serde_json::from_str(&execute(id).await.text).unwrap();
        assert_eq!(repeated, expected);
    }
    runs.update_one(
        filter,
        vec![doc! {"$set":{"finished_at":{"$subtract":["$$NOW",600_000]},
        "answer_expires_at":"$$NOW"}}],
    )
    .await
    .unwrap();
    let closed: Value = serde_json::from_str(&execute(wait["run"].as_str()).await.text).unwrap();
    assert_eq!(closed["error"], "run_not_found", "{closed}");
    assert_eq!(tools.calls.load(SeqCst), 1);
    state.db.drop().await.unwrap();
}
