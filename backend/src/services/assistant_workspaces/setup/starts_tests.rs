use super::*;
use crate::{
    models::{assistant_agent, assistant_settings::AccessMode},
    services::{
        assistant_acknowledgement_service as acks,
        assistant_workspaces::{operations, tests::WS},
    },
};
use std::sync::{Arc, Mutex};
use wiremock::{Mock, ResponseTemplate, matchers::any};

const ME: &str = "mem_00000000000000000000000001";

struct Service {
    role: &'static str,
    member: &'static str,
    revision: u32,
    starts: u32,
    writes: usize,
    unit: &'static str,
    goal: u64,
    period: u64,
    mixed: bool,
    split: Option<(u32, u32)>,
}

impl Service {
    fn answer(&mut self, req: &wiremock::Request, subject: &str) -> ResponseTemplate {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let token = req.headers["authorization"].to_str().unwrap();
        let claims: Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(token.split('.').nth(1).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(claims["sub"], subject);
        let person = claims["sid"].is_string() && claims.get("delegated").is_none();
        if !person {
            assert_eq!(claims["purpose"], "workspace_facts");
            assert_eq!(req.method, "GET");
        }
        let ok = |json: Value| ResponseTemplate::new(200).set_body_json(json);
        if req.url.path() == "/v1/me" {
            return ok(
                json!({"subject":subject,"person_present":person,"memberships":[{
                "member_id":self.member,"role":self.role,"workspace_id":WS,"workspace_name":"Studio"}]}),
            );
        }
        if req.url.path().ends_with("/period-use") {
            return ok(
                json!({"limits":[{"reason":"spend_per_day","limit":100000001,"period_seconds":86400,"used_up":false}],"used_up":false}),
            );
        }
        assert_eq!(req.url.path(), format!("/v1/workspaces/{WS}"));
        if req.method == "PATCH" {
            assert!(person);
            assert_eq!(req.headers["if-match"], r#""7""#);
            assert!(req.headers.contains_key("idempotency-key"));
            let body: Value = req.body_json().unwrap();
            if self.split.is_some() {
                assert_eq!(
                    body,
                    json!({"limits":{"max_depth":10,"max_children":100,
                    "max_runs_per_period":350,"max_spend_micros_per_root":25000001}})
                );
                self.split = Some((10, 100));
                self.goal = 25_000_001;
            } else if self.mixed {
                assert_eq!(
                    body,
                    json!({"limits":{"max_runs_per_period":350,"max_spend_micros_per_root":25000001,"max_spend_micros_per_period":0}})
                );
                self.goal = 25_000_001;
                self.period = 0;
            } else {
                assert_eq!(body, json!({"limits":{"max_runs_per_period":350}}));
            }
            self.starts = 350;
            self.revision += 1;
            self.writes += 1;
            // Committed, but no usable receipt. Read back once.
            return ResponseTemplate::new(200).set_body_string("truncated");
        }
        assert_eq!(req.method, "GET");
        ok(
            json!({"id":WS,"name":"Studio","owner":{"type":"person","id":subject},
            "state":"active","key_prefix":"ST","revision":self.revision,"escalation_contact":ME,
            "spend_unit":self.unit,"created_at":Utc::now(),"updated_at":Utc::now(),
            "limits":{"max_depth":self.split.map(|s|s.0),"max_children":self.split.map(|s|s.1),
            "max_runs_per_period":self.starts,"period_seconds":7200,"max_spend_micros_per_period":self.period,"max_spend_micros_per_root":self.goal}}),
        )
    }
}

#[tokio::test]
async fn chat_split_limits_are_reviewed_rechecked_and_applied_with_other_limits() {
    let (mut f, person) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    let remote = Arc::new(Mutex::new(Service {
        role: "admin",
        member: ME,
        revision: 7,
        starts: 30,
        writes: 0,
        unit: "credit",
        goal: 20_000_000,
        period: 90,
        mixed: false,
        split: None,
    }));
    let service = remote.clone();
    let owner = f.owner.clone();
    Mock::given(any())
        .respond_with(move |r: &wiremock::Request| service.lock().unwrap().answer(r, &owner))
        .mount(&server)
        .await;
    let tool =
        async |args: Value| Box::pin(propose(&f.state, &f.chat, "workspace_settings", &args)).await;
    let current = tool(json!({"workspace_id":WS})).await.unwrap();
    assert_eq!(current["max_depth"], 4);
    assert_eq!(current["max_children"], 20);
    for args in [
        json!({"workspace_id":WS,"max_depth":11}),
        json!({"workspace_id":WS,"max_children":0}),
    ] {
        assert_eq!(tool(args).await, Err(Error::Invalid));
    }
    remote.lock().unwrap().split = Some((5, 18));
    let prepared = tool(
        json!({"workspace_id":WS,"starts":350,"goal_credits":"25.000001",
        "max_depth":10,"max_children":100}),
    )
    .await
    .unwrap();
    let id = prepared["button_id"]
        .as_str()
        .or(prepared["acknowledgement_id"].as_str())
        .unwrap();
    let query = serde_json::from_value(json!({"view":"start_limit","proposal":id})).unwrap();
    let view = Box::pin(operations::read(&f.state, person, query))
        .await
        .unwrap();
    assert_eq!(
        view["split_before"],
        json!({"max_depth":5,"max_children":18})
    );
    assert_eq!(
        view["split_after"],
        json!({"max_depth":10,"max_children":100})
    );
    assert_eq!(view["usage"]["after"]["starts"], 350);
    assert_eq!(view["usage"]["after"]["spend"]["goal"], "25.000001");
    let apply = || {
        Box::pin(operations::change(
            &f.state,
            person,
            serde_json::from_value(
                json!({"key":Uuid::new_v4(),"action":{"kind":"start_limit","proposal":id}}),
            )
            .unwrap(),
        ))
    };
    remote.lock().unwrap().split = Some((5, 19));
    assert_eq!(apply().await, Err(Error::Changed));
    assert_eq!(remote.lock().unwrap().writes, 0);
    remote.lock().unwrap().split = Some((5, 18));
    assert_eq!(apply().await.unwrap(), json!({"ok":true}));
    assert_eq!(remote.lock().unwrap().writes, 1);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_settings_requires_one_signed_click_bound_to_the_reviewed_limit_and_member() {
    let modes = [
        AccessMode::Nyxmode,
        AccessMode::AskEveryTime,
        AccessMode::Autopilot,
    ];
    for (mixed, mode) in [false, true]
        .into_iter()
        .flat_map(|mixed| modes.map(|mode| (mixed, mode)))
    {
        let (mut f, person) = tests::fixture().await;
        let server = tests::directory_fixture(&mut f).await;
        let remote = Arc::new(Mutex::new(Service {
            role: "member",
            member: ME,
            revision: 7,
            starts: 30,
            writes: 0,
            unit: "credit",
            goal: 20_000_000,
            period: 90,
            mixed,
            split: None,
        }));
        let service = remote.clone();
        let owner = f.owner.clone();
        Mock::given(any())
            .respond_with(move |r: &wiremock::Request| service.lock().unwrap().answer(r, &owner))
            .mount(&server)
            .await;
        let db = &f.state.db;
        db.collection::<Document>(assistant_agent::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&f.chat.agent_id},
                doc! {"$set":{"access_mode_override":bson::to_bson(&mode).unwrap()}},
            )
            .await
            .unwrap();
        let mut args = json!({"workspace_id":WS,"starts":350});
        if mixed {
            args["goal_credits"] = json!("25.000001");
            args["period_credits"] = json!("0");
        }
        assert_eq!(
            Box::pin(propose(&f.state, &f.chat, "workspace_settings", &args)).await,
            Err(Error::Refused)
        );
        if mixed {
            let read = Box::pin(propose(
                &f.state,
                &f.chat,
                "workspace_settings",
                &json!({"workspace_id":WS}),
            ))
            .await
            .unwrap();
            assert_eq!(read["goal_credits"], "20");
            assert_eq!(read["period_credits"], "0.00009");
            assert_eq!(read["maximum_period_credits"], "100.000001");
            assert_eq!(read["period_seconds"], 7200);
            assert_eq!(read["can_change"], false);
            assert!(read.get("button_id").is_none());
        }
        remote.lock().unwrap().role = "admin";
        if mixed {
            assert_eq!(
                Box::pin(propose(
                    &f.state,
                    &f.chat,
                    "workspace_settings",
                    &json!({"workspace_id":WS,"period_credits":"100.000002"})
                ))
                .await,
                Err(Error::SpendCeiling(Some(100_000_001)))
            );
            remote.lock().unwrap().unit = "USD";
            assert_eq!(
                Box::pin(propose(&f.state, &f.chat, "workspace_settings", &args)).await,
                Err(Error::Invalid)
            );
            remote.lock().unwrap().unit = "credit";
        }
        let (prepared, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
            &f.state, &f.chat, SETTINGS, &args,
        ))
        .await;
        assert!(!error, "{}", prepared["error"]);
        let card = mode == AccessMode::AskEveryTime;
        let id = prepared[if card {
            "acknowledgement_id"
        } else {
            "button_id"
        }]
        .as_str()
        .unwrap();
        if card {
            assert!(
                Box::pin(acks::decide(db, &f.owner, &f.row.id, id, true))
                    .await
                    .is_err()
            );
        } else {
            let list = Box::pin(human(&f.state, person, "", Request::List(f.row.id.clone())))
                .await
                .unwrap();
            assert_eq!(list["settings_button"], id);
        }
        let query = serde_json::from_value(json!({"view":"start_limit","proposal":id})).unwrap();
        let view = Box::pin(operations::read(&f.state, person, query))
            .await
            .unwrap();
        if mixed {
            assert!(view.get("starts").is_none());
            assert_eq!(
                view["before"],
                json!({"starts":30,"spend":{"goal":"20","period":"0.00009"}})
            );
            assert_eq!(
                view["after"],
                json!({"starts":350,"spend":{"goal":"25.000001","period":"0"}})
            );
        } else {
            assert_eq!(
                view,
                json!({"button":!card,"conversation":f.row.id,"workspace":WS,
            "name":"Studio","seconds":7200,"previous":30,"starts":350})
            );
        }
        let apply = || {
            Box::pin(operations::change(
                &f.state,
                person,
                serde_json::from_value(
                    json!({"key":Uuid::new_v4(),"action":{"kind":"start_limit","proposal":id}}),
                )
                .unwrap(),
            ))
        };
        remote.lock().unwrap().role = "member";
        assert_eq!(apply().await, Err(Error::Refused));
        remote.lock().unwrap().role = "owner";
        remote.lock().unwrap().member = "mem_00000000000000000000000002";
        assert_eq!(apply().await, Err(Error::Refused));
        remote.lock().unwrap().member = ME;
        remote.lock().unwrap().revision = 8;
        assert_eq!(apply().await, Err(Error::Changed));
        remote.lock().unwrap().revision = 7;
        remote.lock().unwrap().starts = 31;
        assert_eq!(apply().await, Err(Error::Changed));
        remote.lock().unwrap().starts = 30;
        if mixed {
            remote.lock().unwrap().goal = 21;
            assert_eq!(apply().await, Err(Error::Changed));
            remote.lock().unwrap().goal = 20_000_000;
        }
        assert_eq!(remote.lock().unwrap().writes, 0);
        assert_eq!(apply().await.unwrap(), json!({"ok":true}));
        assert!(apply().await.is_err());
        assert_eq!(remote.lock().unwrap().writes, 1);
        if mixed {
            let replica = security_readiness_service::overlapping_test_replica(db).await;
            security_readiness_service::remove_test_replica_capability(db, &replica, SPEND_READY)
                .await;
            let lower = json!({"workspace_id":WS,"goal_credits":"10"});
            assert_eq!(
                Box::pin(propose(&f.state, &f.chat, "workspace_settings", &lower)).await,
                Err(Error::Unavailable)
            );
            assert_eq!(remote.lock().unwrap().writes, 1);
        }
        db.drop().await.unwrap();
    }
}
