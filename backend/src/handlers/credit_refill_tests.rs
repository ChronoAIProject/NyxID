use super::*;
use crate::models::{
    billing_target::BillingTargetKind,
    credit_grant::CreditGrant,
    credit_schedule::{CreditExpiryPolicy, ScheduleRecurrence, ScheduleTiming},
    credits::Credits,
};
use crate::services::billing::{refills, schedules};

const R: &str = "/api/v1/admin/credits/refills";

async fn tick(db: &Database, allocations: bool, limit: usize) -> crate::errors::AppResult<bool> {
    refills::tick(db, allocations, limit, &mut None).await
}

async fn with_snapshot_history(test: impl AsyncFnOnce(Fixture)) {
    let f = Fixture::new().await;
    crate::services::encrypted_record_census::tests::with_history(&f.db.clone(), 120, test(f))
        .await;
}

impl Fixture {
    async fn schedule(&self, timing: ScheduleTiming, users: &[String]) -> Value {
        self.enable().await;
        let s = schedules::create_schedule(
            &self.db,
            schedules::CreateScheduleInput {
                allow_org_transfer: true,
                amount: None,
                service_limits: vec![],
                request_id: None,
                amount_credits: 10,
                recurrence: ScheduleRecurrence::Daily,
                timing,
                expiry: CreditExpiryPolicy::EndOfPeriod,
                target_kind: BillingTargetKind::SelectedUsers,
                target_user_ids: users.to_vec(),
                target_org_ids: vec![],
                target_group_ids: vec![],
                all_services: true,
                service_refs: vec![],
                reason: None,
                created_by: Uuid::new_v4().to_string(),
            },
        )
        .await
        .unwrap();
        json!({"schedule_id":s.id,"expected_updated_at":offers::admin::timestamp(s.updated_at),"request_id":Uuid::new_v4(),"target_kind":"all_users"})
    }

    async fn job(&self, id: &str) -> Value {
        self.ok("GET", &format!("{R}/{id}"), &self.admin, json!({}))
            .await
    }

    async fn action(&self, id: &str, action: &str) -> Value {
        self.ok(
            "POST",
            &format!("{R}/{id}/{action}"),
            &self.admin,
            json!({}),
        )
        .await
    }

    async fn preview(&self, body: &Value) -> String {
        let job = self.ok("POST", R, &self.admin, body.clone()).await;
        fields(
            &job,
            "confirm_by confirmed_at created_at created_by id issued maximum missing mode nothing people processed schedule_id skipped state target_group_ids target_kind target_org_ids target_user_ids",
        );
        assert_eq!(job["state"], "previewing");
        assert_eq!(self.ok("POST", R, &self.admin, body.clone()).await, job);
        let id = job["id"].as_str().unwrap();
        tick(&self.db, true, 50).await.unwrap();
        assert_eq!(self.job(id).await["state"], "ready");
        id.into()
    }

    async fn run_refill(&self, body: &Value) -> Value {
        let id = self.preview(body).await;
        assert_eq!(self.action(&id, "confirm").await["state"], "running");
        tick(&self.db, true, 50).await.unwrap();
        self.job(&id).await
    }
}

#[tokio::test]
async fn restart_replay_stop_and_audit() {
    with_snapshot_history(async |f| {
        let users = [f.person().await.0, f.person().await.0, f.person().await.0];
        let mut body = f.schedule(ScheduleTiming::Calendar, &users).await;
        let id = f.preview(&body).await;
        let job = f.job(&id).await;
        assert_eq!(job["people"], 3);
        assert_eq!(job["missing"], 3);
        assert_eq!(job["maximum"], "30");
        assert_eq!(job["mode"], "fill");
        body["mode"] = json!("add");
        assert_eq!(
            f.request("POST", R, &f.admin, body.clone()).await.1["details"]["reason"],
            "key_reused"
        );
        let running = f.action(&id, "confirm").await;
        assert_eq!(f.action(&id, "confirm").await, running);
        let intents = f.db.collection::<Document>("security_effect_intents");

        tick(&f.db, true, 1).await.unwrap();
        assert_eq!(f.job(&id).await["processed"], 1);
        tick(&f.db, true, 50).await.unwrap();
        let done = f.action(&id, "confirm").await;
        assert_eq!(done["state"], "completed");
        assert_eq!(done["issued"], "30");
        assert_eq!(done["processed"], 3);
        assert_eq!(
            intents
                .count_documents(doc! {
                    "event.event_type":"billing.refill.issued",
                    "event.event_data.refill_id":&id,
                    "event.user_id":done["created_by"].as_str().unwrap()
                })
                .await
                .unwrap(),
            3
        );
        assert_eq!(f.action(&id, "stop").await, done);
        assert_eq!(
            f.db.collection::<Document>("credit_grants")
                .count_documents(doc! {})
                .await
                .unwrap(),
            3
        );
        body["request_id"] = json!(Uuid::new_v4());
        let id = f.preview(&body).await;
        f.action(&id, "confirm").await;
        tick(&f.db, true, 1).await.unwrap();
        let stopped = f.action(&id, "stop").await;
        tick(&f.db, true, 50).await.unwrap();
        assert_eq!(stopped["state"], "stopped");
        assert_eq!(stopped["issued"], "10");
        assert_eq!(
            f.db.collection::<Document>("credit_refill_items")
                .count_documents(doc! {"refill_id":&id})
                .await
                .unwrap(),
            3
        );
        assert_eq!(f.action(&id, "confirm").await, stopped);
        let list = f
            .ok("GET", &format!("{R}?limit=1"), &f.admin, json!({}))
            .await;
        let next = list["next"].as_str().unwrap();
        let last = f
            .ok("GET", &format!("{R}?after={next}"), &f.admin, json!({}))
            .await;
        assert!(last["items"][0]["id"].as_str().unwrap() > next);
        assert!(last["next"].is_null());
    })
    .await;
}

#[tokio::test]
async fn holds_settlement_transfers_and_concurrent_fill() {
    with_snapshot_history(async |f| {
        let user = f.person().await.0;
        let mut body = f.schedule(ScheduleTiming::Recipient, &[user]).await;
        assert_eq!(f.run_refill(&body).await["issued"], "10");
        let rows = f.db.collection::<CreditGrant>("credit_grants");
        let base = rows.find_one(doc! {}).await.unwrap().unwrap();
        let due =
            f.db.collection::<Document>("credit_schedule_recipients")
                .find_one(doc! {})
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            due.get_datetime("next_due_at").unwrap().to_chrono(),
            base.expires_at.unwrap()
        );
        let limited = doc! {
            "key":"limited","service_ids":["service"],"service_slugs":[],
            "limit":Credits::from_whole(8),"consumed":Credits::from_whole(2),
            "reserved":Credits::from_whole(1)
        };
        let held = doc! {
            "remaining":Credits::from_whole(4),"reserved":Credits::from_whole(3),
            "transferred_out":Credits::from_whole(2),"service_limits":[limited]
        };
        rows.update_one(doc! {"_id":&base.id}, doc! {"$set":held})
            .await
            .unwrap();
        body["request_id"] = json!(Uuid::new_v4());
        let a = f.preview(&body).await;
        body["request_id"] = json!(Uuid::new_v4());
        let b = f.preview(&body).await;
        for id in [&a, &b] {
            assert_eq!(f.job(id).await["maximum"], "4");
            f.action(id, "confirm").await;
        }
        let lock = doc! {
            "operation_id":"op","usage_row_id":"usage","reserved":Credits::from_whole(3),
            "consume":Credits::ZERO,"applied":false,"updated_at":bson::DateTime::now()
        };
        rows.update_one(
            doc! {"_id":&base.id},
            doc! {"$set":{"active_settlement":lock}},
        )
        .await
        .unwrap();
        tick(&f.db, true, 50).await.unwrap();
        assert_eq!(f.job(&a).await["processed"], 0);
        rows.update_one(
            doc! {"_id":&base.id},
            doc! {"$unset":{"active_settlement":1}},
        )
        .await
        .unwrap();
        let (x, y) = tokio::join!(
            refills::advance(&f.db, &a, 50),
            refills::advance(&f.db, &b, 50)
        );
        x.unwrap();
        y.unwrap();
        tick(&f.db, true, 50).await.unwrap();
        assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 2);
        let grant = rows
            .find_one(doc! {"refill_origin.base_grant_id":&base.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(grant.amount, Credits::from_whole(4));
        assert_eq!(grant.expires_at, base.expires_at);
        assert_eq!(grant.service_limits[0].limit, grant.amount);
        assert_eq!(grant.service_limits[0].consumed, Credits::ZERO);
        assert_eq!(grant.service_limits[0].reserved, Credits::ZERO);
        assert!(grant.schedule_origin.is_none() && !grant.allow_org_transfer);
        assert_eq!(
            grant.id,
            Uuid::new_v5(
                &Uuid::NAMESPACE_OID,
                format!("refill-grant:{}:{}", grant.batch_id, base.recipient_user_id).as_bytes()
            )
            .to_string()
        );
        assert!(grant.issued_ledgered_at.is_some());
        body["request_id"] = json!(Uuid::new_v4());
        assert_eq!(f.run_refill(&body).await["nothing"], 1);
        body["request_id"] = json!(Uuid::new_v4());
        body["mode"] = json!("add");
        assert_eq!(f.run_refill(&body).await["issued"], "10");
    })
    .await;
}

#[tokio::test]
async fn changed_schedule_expired_preview_and_creator() {
    with_snapshot_history(async |f| {
        let user = f.person().await.0;
        let mut body = f.schedule(ScheduleTiming::Calendar, &[user]).await;
        let id = f.preview(&body).await;
        let other = Fixture::with_db(f.db.clone()).await;
        let path = format!("{R}/{id}/confirm");
        let (status, error) = other.request("POST", &path, &other.admin, json!({})).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(error["details"]["reason"], "not_creator");
        f.db.collection::<Document>("credit_refills")
            .update_one(
                doc! {"_id":&id},
                doc! {"$set":{"confirm_by":bson::DateTime::from_millis(1)}},
            )
            .await
            .unwrap();
        assert_eq!(
            f.request("POST", &path, &f.admin, json!({})).await.1["details"]["reason"],
            "stale"
        );
        assert_eq!(f.job(&id).await["state"], "stale");
        let items = f.db.collection::<Document>("credit_refill_items");
        assert_eq!(
            items.count_documents(doc! {"refill_id":&id}).await.unwrap(),
            1
        );
        tick(&f.db, true, 50).await.unwrap();
        assert_eq!(
            f.db.collection::<Document>("credit_refill_items")
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        body["request_id"] = json!(Uuid::new_v4());
        let id = f.preview(&body).await;
        assert_eq!(other.action(&id, "stop").await["state"], "stopped");
        assert_eq!(
            items.count_documents(doc! {"refill_id":&id}).await.unwrap(),
            1
        );
        tick(&f.db, true, 50).await.unwrap();
        assert_eq!(
            f.db.collection::<Document>("credit_refill_items")
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    })
    .await;
}

#[tokio::test]
async fn edit_pause_and_rollover_interrupt_running_jobs() {
    with_snapshot_history(async |f| {
        let users = [f.person().await.0, f.person().await.0];
        for change in ["edit", "pause", "rollover"] {
            let body = f.schedule(ScheduleTiming::Calendar, &users).await;
            let id = f.preview(&body).await;
            f.action(&id, "confirm").await;
            tick(&f.db, true, 1).await.unwrap();
            assert_eq!(f.job(&id).await["processed"], 1);
            if change == "rollover" {
                schedules::TEST_CALENDAR_NOW
                    .scope(Utc::now() + Duration::days(1), tick(&f.db, true, 50))
                    .await
                    .unwrap();
            } else {
                let update = if change == "pause" {
                    doc! {"is_active":false}
                } else {
                    doc! {"updated_at":bson::DateTime::from_millis(0)}
                };
                f.db.collection::<Document>("credit_schedules")
                    .update_one(
                        doc! {"_id":body["schedule_id"].as_str().unwrap()},
                        doc! {"$set":update},
                    )
                    .await
                    .unwrap();
                tick(&f.db, true, 50).await.unwrap();
            }
            let job = f.job(&id).await;
            assert_eq!(job["state"], "stale");
            assert_eq!(job["processed"], 1);
        }
    })
    .await;
}

#[tokio::test]
async fn missing_seed_races_ordinary_issuance_and_recovery() {
    with_snapshot_history(async |f| {
        f.db.collection::<Document>("credit_schedule_recipients")
            .create_index(
                mongodb::IndexModel::builder()
                    .keys(doc! {"schedule_id":1,"recipient_user_id":1})
                    .options(
                        mongodb::options::IndexOptions::builder()
                            .unique(true)
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();
        for timing in [ScheduleTiming::Calendar, ScheduleTiming::Recipient] {
            let user = f.person().await.0;
            let body = f.schedule(timing, std::slice::from_ref(&user)).await;
            let id = f.preview(&body).await;
            f.action(&id, "confirm").await;
            let (worker, issuer) = tokio::join!(
                tick(&f.db, true, 50),
                schedules::disburse_due(&f.db, Utc::now(), 50)
            );
            worker.unwrap();
            issuer.unwrap();
            tick(&f.db, true, 50).await.unwrap();
            let rows = f.db.collection::<CreditGrant>("credit_grants");
            assert_eq!(
                rows.count_documents(doc! {"recipient_user_id":&user})
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(f.job(&id).await["processed"], 1);
            let mut add = body;
            add["mode"] = json!("add");
            add["request_id"] = json!(Uuid::new_v4());
            let id = f.preview(&add).await;
            f.action(&id, "confirm").await;
            refills::SKIP_POSTING
                .scope((), tick(&f.db, true, 50))
                .await
                .unwrap();
            let grant = rows.find_one(doc! {"batch_id":&id}).await.unwrap().unwrap();
            assert!(grant.issued_ledgered_at.is_none());
            assert_eq!(f.job(&id).await["issued"], "10");
            grants::recover_unledgered_events(&f.db, Utc::now())
                .await
                .unwrap();
            assert!(
                rows.find_one(doc! {"_id":&grant.id})
                    .await
                    .unwrap()
                    .unwrap()
                    .issued_ledgered_at
                    .is_some()
            );
            assert_eq!(
                f.db.collection::<Document>("billing_ledger")
                    .count_documents(doc! {"reference_id":grant.id,"movement":"grant_issued"})
                    .await
                    .unwrap(),
                1
            );
        }
    })
    .await;
}

#[tokio::test]
async fn calendar_uses_issuer_clock_and_database_expiry() {
    with_snapshot_history(async |f| {
        let user = f.person().await.0;
        let body = f.schedule(ScheduleTiming::Calendar, &[user]).await;
        let tomorrow = Utc::now() + Duration::days(1);
        let job = schedules::TEST_CALENDAR_NOW
            .scope(tomorrow, f.run_refill(&body))
            .await;
        assert_eq!(job["issued"], "10");
        let grant =
            f.db.collection::<CreditGrant>("credit_grants")
                .find_one(doc! {})
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            grant.schedule_origin.unwrap().period_start,
            schedules::schedule_period(ScheduleRecurrence::Daily, tomorrow).start
        );
        assert!(grant.created_at < tomorrow - Duration::hours(12));
    })
    .await;
}

#[tokio::test]
async fn missing_capability_and_gate_do_not_issue() {
    let f = Fixture::new().await;
    let user = f.person().await.0;
    let body = f.schedule(ScheduleTiming::Calendar, &[user]).await;
    let job = f.ok("POST", R, &f.admin, body).await;
    let id = job["id"].as_str().unwrap();
    let old = security_readiness_service::overlapping_test_replica(&f.db).await;
    security_readiness_service::remove_test_replica_capability(&f.db, &old, refills::READINESS)
        .await;
    assert_eq!(
        f.ok("GET", PUBLIC, "", Value::Null).await,
        json!({"enabled":true,"refills":false,"items":[]})
    );
    assert_eq!(
        f.request("GET", R, &f.admin, json!({})).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(!tick(&f.db, true, 50).await.unwrap());
    assert!(!tick(&f.db, false, 50).await.unwrap());
    let rows = f.db.collection::<Document>("credit_refills");
    assert_eq!(
        rows.count_documents(doc! {"_id":id,"state":"previewing"})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn invalid_request_and_creator_precedence() {
    let f = Fixture::new().await;
    let user = f.person().await.0;
    let mut body = f
        .schedule(ScheduleTiming::Calendar, std::slice::from_ref(&user))
        .await;
    for bad in [
        json!({"target_user_ids":[user]}),
        json!({"target_kind":"groups"}),
        json!({"target_kind":"org_members","target_org_ids":["bad"]}),
        json!({"mode":"unknown"}),
        json!({"extra":true}),
        json!({"expected_updated_at":"bad"}),
    ] {
        let mut request = body.clone();
        request
            .as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        let (status, err) = f.request("POST", R, &f.admin, request).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(err["error_code"], 1008);
    }
    body["expected_updated_at"] = json!("2020-01-01T00:00:00.000Z");
    assert_eq!(
        f.request("POST", R, &f.admin, body.clone()).await.1["details"]["reason"],
        "stale"
    );
    f.db.collection::<Document>("credit_schedules")
        .update_one(doc! {}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(
        f.request("POST", R, &f.admin, body).await.1["details"]["reason"],
        "invalid_state"
    );
}

#[tokio::test]
async fn frozen_calendar_terms_and_quote_ceiling() {
    with_snapshot_history(async |f| {
        let user = f.person().await.0;
        let mut body = f.schedule(ScheduleTiming::Calendar, &[user]).await;
        schedules::disburse_due(&f.db, Utc::now(), 50)
            .await
            .unwrap();
        let grants = f.db.collection::<CreditGrant>("credit_grants");
        grants
            .update_one(doc! {}, doc! {"$set":{"remaining":Credits::from_whole(4)}})
            .await
            .unwrap();
        f.db.collection::<Document>("credit_schedules")
            .update_one(doc! {}, doc! {"$set":{"amount":Credits::from_whole(20)}})
            .await
            .unwrap();
        let id = f.preview(&body).await;
        assert_eq!(f.job(&id).await["maximum"], "6");
        grants
            .update_one(doc! {}, doc! {"$set":{"remaining":Credits::from_whole(3)}})
            .await
            .unwrap();
        f.action(&id, "confirm").await;
        tick(&f.db, true, 50).await.unwrap();
        assert_eq!(f.job(&id).await["issued"], "6");
        assert_eq!(f.job(&id).await["skipped"], 0);
        let paid = grants
            .find_one(doc! {"batch_id":&id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(paid.amount, Credits::from_whole(6));
        body["request_id"] = json!(Uuid::new_v4());
        let id = f.preview(&body).await;
        assert_eq!(f.job(&id).await["maximum"], "1");
        grants
            .update_one(
                doc! {"schedule_origin":{"$exists":true}},
                doc! {"$set":{"remaining":Credits::from_pico(3_500_000_000_000).unwrap()}},
            )
            .await
            .unwrap();
        f.action(&id, "confirm").await;
        tick(&f.db, true, 50).await.unwrap();
        assert_eq!(f.job(&id).await["issued"], "0.5");
        for status in ["revoked", "expired"] {
            grants
                .update_one(
                    doc! {"schedule_origin":{"$exists":true}},
                    doc! {"$set":{"status":status}},
                )
                .await
                .unwrap();
            body["mode"] = json!("add");
            body["request_id"] = json!(Uuid::new_v4());
            assert_eq!(f.run_refill(&body).await["nothing"], 1);
        }
    })
    .await;
}

#[tokio::test]
async fn lost_snapshot_is_stale_and_corrupt_items_fail_closed() {
    with_snapshot_history(async |f| {
        let mut body = f
            .schedule(ScheduleTiming::Calendar, &[f.person().await.0])
            .await;
        let job = f.ok("POST", R, &f.admin, body.clone()).await;
        let id = job["id"].as_str().unwrap();
        let items = f.db.collection::<Document>("credit_refill_items");
        items
            .insert_one(doc! {"_id":Uuid::new_v4().to_string(),"refill_id":id,
            "user_id":Uuid::new_v4().to_string()})
            .await
            .unwrap();
        f.db.collection::<Document>("credit_refills")
            .update_one(
                doc! {"_id":id},
                doc! {"$set":{"snapshot":bson::Timestamp{time:1,increment:1}}},
            )
            .await
            .unwrap();
        tick(&f.db, true, 50).await.unwrap();
        assert_eq!(f.job(id).await["state"], "stale");
        let stale =
            f.db.collection::<Document>("credit_refills")
                .find_one(doc! {"_id":id})
                .await
                .unwrap()
                .unwrap();
        assert_eq!(stale.get_str("stale_reason").ok(), Some("snapshot_expired"));
        assert_eq!(
            items.count_documents(doc! {"refill_id":id}).await.unwrap(),
            1
        );
        tick(&f.db, true, 50).await.unwrap();
        assert_eq!(
            items.count_documents(doc! {"refill_id":id}).await.unwrap(),
            0
        );
        body["request_id"] = json!(Uuid::new_v4());
        let id = f.preview(&body).await;
        f.action(&id, "confirm").await;
        f.db.collection::<Document>("credit_refill_items")
            .delete_many(doc! {"refill_id":&id})
            .await
            .unwrap();
        tick(&f.db, true, 50).await.unwrap();
        assert_eq!(f.job(&id).await["state"], "failed");
    })
    .await;
}

#[tokio::test]
async fn target_intersection_is_frozen_then_checked_live() {
    with_snapshot_history(async |f| {
        let group = Uuid::new_v4().to_string();
        let users = [f.person().await.0, f.person().await.0, f.person().await.0];
        let mut body = f.schedule(ScheduleTiming::Recipient, &users[..2]).await;
        body["target_kind"] = json!("groups");
        body["target_group_ids"] = json!([group]);
        let people = f.db.collection::<Document>(USERS);
        people
            .update_many(
                doc! {"_id":{"$in":[&users[0],&users[2]]}},
                doc! {"$set":{"group_ids":[&group]}},
            )
            .await
            .unwrap();
        let job = f.ok("POST", R, &f.admin, body).await;
        let id = job["id"].as_str().unwrap();
        people
            .update_many(doc! {}, doc! {"$set":{"group_ids":[]}})
            .await
            .unwrap();
        tick(&f.db, true, 50).await.unwrap();
        assert_eq!(f.job(id).await["people"], 1);
        f.action(id, "confirm").await;
        tick(&f.db, true, 50).await.unwrap();
        assert_eq!(f.job(id).await["skipped"], 1);
        assert_eq!(f.job(id).await["issued"], "0");
    })
    .await;
}

#[tokio::test]
async fn credit_refill_gate_and_validation() {
    let f = Fixture::new().await;
    assert_eq!(
        f.request("GET", R, &f.admin, json!({})).await.0,
        StatusCode::NOT_FOUND
    );
    f.enable().await;
    assert_eq!(
        f.request("GET", PUBLIC, &f.admin, json!({})).await.1["refills"],
        true
    );
    assert_eq!(
        f.request("POST", R, &f.admin, json!({})).await.0,
        StatusCode::BAD_REQUEST
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn preview_spans_pages_before_snapshot_history_expires() {
    with_snapshot_history(async |f| {
        let org = Uuid::new_v4().to_string();
        let users: Vec<_> = (0..101).map(|_| Uuid::new_v4().to_string()).collect();
        let people: Vec<_> = users
            .iter()
            .map(|id| test_user(id, UserType::Person))
            .collect();
        f.db.collection(USERS).insert_many(people).await.unwrap();
        let mut body = f.schedule(ScheduleTiming::Recipient, &users).await;
        body["target_kind"] = json!("org_members");
        body["target_org_ids"] = json!([org]);
        f.db.collection(USERS)
            .insert_one(test_user(&org, UserType::Org))
            .await
            .unwrap();
        let memberships: Vec<_> = users
            .iter()
            .map(|user| {
                doc! {
                    "_id":Uuid::new_v4().to_string(),"org_user_id":&org,"member_user_id":user,
                    "revoked_at":bson::Bson::Null
                }
            })
            .collect();
        f.db.collection("org_memberships")
            .insert_many(memberships)
            .await
            .unwrap();
        let job = f.ok("POST", R, &f.admin, body).await;
        let id = job["id"].as_str().unwrap();
        let path = format!("{R}/{id}/confirm");
        assert_eq!(
            f.request("POST", &path, &f.admin, json!({})).await.1["details"]["reason"],
            "invalid_state"
        );
        tick(&f.db, true, 50).await.unwrap();
        let ready = f.job(id).await;
        assert_eq!(ready["state"], "ready");
        assert_eq!(ready["people"], users.len());
        assert_eq!(ready["missing"], users.len());
        assert_eq!(ready["maximum"], "1010");
        f.action(id, "stop").await;
        let items = f.db.collection::<Document>("credit_refill_items");
        let filter = doc! {"refill_id":id};
        for left in [101, 51, 1, 0] {
            assert_eq!(items.count_documents(filter.clone()).await.unwrap(), left);
            tick(&f.db, true, 50).await.unwrap();
        }
        assert_eq!(
            f.db.collection::<Document>("credit_refills")
                .count_documents(doc! {"_id":id,"cleanup_pending":true})
                .await
                .unwrap(),
            0
        );
    })
    .await;
}

#[tokio::test]
async fn requires_strict_json_objects() {
    let f = Fixture::new().await;
    let body = f
        .schedule(ScheduleTiming::Calendar, &[f.person().await.0])
        .await;
    let id = f.ok("POST", R, &f.admin, body.clone()).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    for action in ["confirm", "stop"] {
        let (status, error) = f
            .request("POST", &format!("{R}/{id}/{action}"), &f.admin, json!([]))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error["error_code"], 1008);
    }
    let positional = json!([
        Uuid::new_v4(),
        body["expected_updated_at"],
        body["schedule_id"],
        "fill",
        "all_users"
    ]);
    assert_eq!(
        f.request("POST", R, &f.admin, positional).await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn accepts_version_as_returned_by_the_schedule() {
    let f = Fixture::new().await;
    let mut body = f
        .schedule(ScheduleTiming::Calendar, &[f.person().await.0])
        .await;
    let whole_second = bson::DateTime::from_millis(1_800_000_000_000);
    f.db.collection::<Document>("credit_schedules")
        .update_one(doc! {}, doc! {"$set":{"updated_at":whole_second}})
        .await
        .unwrap();
    body["expected_updated_at"] = json!(whole_second.to_chrono());
    body["request_id"] = json!(Uuid::new_v4());
    assert_eq!(f.ok("POST", R, &f.admin, body).await["state"], "previewing");
}

#[tokio::test]
async fn erasure_after_preview_skips_one_person_and_continues() {
    with_snapshot_history(async |f| {
        let mut users = [f.person().await.0, f.person().await.0];
        users.sort();
        let body = f.schedule(ScheduleTiming::Calendar, &users).await;
        let id = f.preview(&body).await;
        f.action(&id, "confirm").await;
        f.db.collection::<Document>(crate::services::erasure_admission::COLLECTION)
            .update_one(
                doc! {"_id":&users[0]},
                doc! {"$set":{"erasure_accepted":true}},
            )
            .upsert(true)
            .await
            .unwrap();
        tick(&f.db, true, 50).await.unwrap();
        let done = f.job(&id).await;
        assert_eq!(done["state"], "completed");
        assert_eq!(done["skipped"], 1);
        assert_eq!(done["processed"], 2);
        let grants = f.db.collection::<CreditGrant>("credit_grants");
        assert_eq!(grants.count_documents(doc! {}).await.unwrap(), 1);
        assert_eq!(
            grants
                .find_one(doc! {})
                .await
                .unwrap()
                .unwrap()
                .recipient_user_id,
            users[1]
        );
    })
    .await;
}

#[tokio::test]
async fn confirm_detects_a_pause_even_before_preview_finishes() {
    let f = Fixture::new().await;
    let body = f
        .schedule(ScheduleTiming::Calendar, &[f.person().await.0])
        .await;
    let job = f.ok("POST", R, &f.admin, body).await;
    let id = job["id"].as_str().unwrap();
    f.db.collection::<Document>("credit_schedules")
        .update_one(doc! {}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    let (status, error) = f
        .request("POST", &format!("{R}/{id}/confirm"), &f.admin, json!({}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["details"]["reason"], "stale");
    assert_eq!(f.job(id).await["state"], "stale");
}

#[tokio::test]
async fn consumed_reclaim_blocks_both_modes_before_and_after_preview() {
    with_snapshot_history(async |f| {
        let mut body = f
            .schedule(ScheduleTiming::Calendar, &[f.person().await.0])
            .await;
        assert_eq!(f.run_refill(&body).await["issued"], "10");
        let grants = f.db.collection::<CreditGrant>("credit_grants");
        let base = grants.find_one(doc! {}).await.unwrap().unwrap();
        grants
            .update_one(
                doc! {"_id":&base.id},
                doc! {"$set":{"remaining":Credits::ZERO,"status":"consumed"}},
            )
            .await
            .unwrap();
        let mut ready = Vec::new();
        for mode in ["fill", "add"] {
            body["request_id"] = json!(Uuid::new_v4());
            body["mode"] = json!(mode);
            let id = f.preview(&body).await;
            assert_eq!(f.job(&id).await["maximum"], "10");
            ready.push(id);
        }
        let (_, changed) = grants::request_revoke_grant(&f.db, &base.id, None)
            .await
            .unwrap();
        assert!(changed);
        for id in ready {
            f.action(&id, "confirm").await;
            tick(&f.db, true, 50).await.unwrap();
            let job = f.job(&id).await;
            assert_eq!(job["issued"], "0");
            assert_eq!(job["skipped"], 1);
        }
        for mode in ["fill", "add"] {
            body["request_id"] = json!(Uuid::new_v4());
            body["mode"] = json!(mode);
            let job = f.run_refill(&body).await;
            assert_eq!(job["nothing"], 1);
            assert_eq!(job["maximum"], "0");
        }
        assert_eq!(grants.count_documents(doc! {}).await.unwrap(), 1);
    })
    .await;
}

#[tokio::test]
async fn preview_continues_past_the_schedule_budget() {
    let f = Fixture::new().await;
    crate::services::encrypted_record_census::tests::with_history(&f.db, 300, async {
        let count = schedules::MAX_RECIPIENTS_PER_TICK + 1;
        let group = Uuid::new_v4().to_string();
        let people = (0..count)
            .map(|_| {
                doc! {
                    "_id":Uuid::new_v4().to_string(),"is_active":true,"group_ids":[&group]
                }
            })
            .collect::<Vec<_>>();
        f.db.collection(USERS).insert_many(people).await.unwrap();
        let mut body = f
            .schedule(ScheduleTiming::Calendar, &[f.person().await.0])
            .await;
        f.db.collection::<Document>("credit_schedules")
            .update_one(
                doc! {},
                doc! {"$set":{"target_kind":"all_users","target_user_ids":[]}},
            )
            .await
            .unwrap();
        body["target_kind"] = json!("groups");
        body["target_group_ids"] = json!([group]);
        let job = f.ok("POST", R, &f.admin, body).await;
        let id = job["id"].as_str().unwrap();
        tick(&f.db, true, 50).await.unwrap();
        let ready = f.job(id).await;
        assert_eq!(ready["state"], "ready");
        assert_eq!(ready["people"], count);
        assert_eq!(ready["maximum"], (count * 10).to_string());
    })
    .await;
}

#[tokio::test]
async fn preview_intersects_active_organizations_and_deduplicates_members() {
    with_snapshot_history(async |f| {
        let mut users = [f.person().await.0, f.person().await.0, f.person().await.0];
        users.sort();
        let mut body = f.schedule(ScheduleTiming::Recipient, &users).await;
        let orgs: Vec<_> = (0..4).map(|_| Uuid::new_v4().to_string()).collect();
        for (i, org) in orgs.iter().enumerate() {
            let mut account = test_user(org, UserType::Org);
            account.is_active = i != 3;
            f.db.collection(USERS).insert_one(account).await.unwrap();
        }
        for (user, org, revoked) in [
            (0, 0, false),
            (0, 1, false),
            (0, 2, false),
            (1, 1, false),
            (1, 2, true),
            (2, 0, false),
            (2, 3, false),
        ] {
            f.db.collection("org_memberships")
                .insert_one(doc! {
                    "_id":Uuid::new_v4().to_string(), "org_user_id":&orgs[org],
                    "member_user_id":&users[user], "revoked_at":revoked.then(bson::DateTime::now)
                })
                .await
                .unwrap();
        }
        f.db.collection::<Document>("credit_schedules")
            .update_one(
                doc! {},
                doc! {"$set":{"target_kind":"org_members","target_user_ids":[],
                "target_org_ids":[&orgs[0],&orgs[1]]}},
            )
            .await
            .unwrap();
        body["target_kind"] = json!("org_members");
        body["target_org_ids"] = json!(&orgs[2..]);
        let job = f.ok("POST", R, &f.admin, body).await;
        let id = job["id"].as_str().unwrap();
        tick(&f.db, true, 1).await.unwrap();
        assert_eq!(f.job(id).await["people"], 1);
        let items = f.db.collection::<Document>("credit_refill_items");
        assert_eq!(
            items
                .count_documents(doc! {"refill_id":id,"user_id":&users[0]})
                .await
                .unwrap(),
            1
        );
    })
    .await;
}

#[tokio::test]
async fn recipient_pages_use_creation_time_and_only_elapsed_windows_skip() {
    with_snapshot_history(async |f| {
        let mut users = [f.person().await.0, f.person().await.0];
        users.sort();
        let body = f.schedule(ScheduleTiming::Recipient, &users).await;
        let anchor = bson::DateTime::from_chrono(Utc::now() - Duration::hours(25));
        f.db.collection("credit_schedule_recipients").insert_one(doc! {
            "_id":Uuid::new_v4().to_string(),"schedule_id":body["schedule_id"].as_str().unwrap(),
            "recipient_user_id":&users[1],"anchor_at":anchor,"next_due_at":anchor,
            "is_eligible":true,"created_at":anchor,"updated_at":anchor
        }).await.unwrap();
        let job = f.ok("POST", R, &f.admin, body).await;
        let id = job["id"].as_str().unwrap();
        let created = bson::DateTime::from_chrono(Utc::now() - Duration::hours(2));
        f.db.collection::<Document>("credit_refills")
            .update_one(doc! {"_id":id}, doc! {"$set":{"created_at":created}})
            .await
            .unwrap();
        tick(&f.db, true, 1).await.unwrap();
        let items = f.db.collection::<Document>("credit_refill_items");
        for (user, start) in users.iter().zip([created, anchor]) {
            let item = items
                .find_one(doc! {"refill_id":id,"user_id":user})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(*item.get_datetime("start").unwrap(), start);
        }
        f.action(id, "confirm").await;
        tick(&f.db, true, 50).await.unwrap();
        let done = f.job(id).await;
        assert_eq!(done["state"], "completed");
        assert_eq!(done["processed"], 2);
        assert_eq!(done["skipped"], 1);
        assert_eq!(done["issued"], "10");
    })
    .await;
}

#[tokio::test]
async fn missing_calendar_record_preserves_the_base_grant_terms() {
    with_snapshot_history(async |f| {
        let mut body = f
            .schedule(ScheduleTiming::Calendar, &[f.person().await.0])
            .await;
        assert_eq!(f.run_refill(&body).await["issued"], "10");
        let grants = f.db.collection::<CreditGrant>("credit_grants");
        grants
            .update_one(
                doc! {},
                doc! {"$set":{
                    "remaining":Credits::from_whole(4),"expires_at":bson::Bson::Null,
                    "scope":{"all_services":false,"service_ids":["limited"]},
                    "service_limits":[{"key":"limited","service_ids":["limited"],"service_slugs":[],
                        "limit":Credits::from_whole(8),"consumed":Credits::from_whole(6)}]
                }},
            )
            .await
            .unwrap();
        let base = grants.find_one(doc! {}).await.unwrap().unwrap();
        f.db.collection::<Document>("credit_schedules")
            .update_one(doc! {}, doc! {"$set":{"amount":Credits::from_whole(20)}})
            .await
            .unwrap();
        f.db.collection::<Document>("credit_schedule_periods")
            .delete_one(doc! {})
            .await
            .unwrap();
        body["request_id"] = json!(Uuid::new_v4());
        let id = f.preview(&body).await;
        assert_eq!(f.job(&id).await["maximum"], "6");
        f.action(&id, "confirm").await;
        tick(&f.db, true, 50).await.unwrap();
        let paid = grants
            .find_one(doc! {"batch_id":&id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(paid.amount, Credits::from_whole(6));
        assert_eq!(paid.scope, base.scope);
        assert_eq!(paid.expires_at, base.expires_at);
        assert_eq!(paid.service_limits[0].limit, paid.amount);
        assert_eq!(paid.service_limits[0].consumed, Credits::ZERO);
    })
    .await;
}

#[tokio::test]
async fn rollover_at_payout_blocks_even_non_expiring_grants() {
    with_snapshot_history(async |f| {
        for timing in [ScheduleTiming::Calendar, ScheduleTiming::Recipient] {
            let mut body = f.schedule(timing, &[f.person().await.0]).await;
            f.db.collection::<Document>("credit_schedules")
                .update_one(
                    doc! {"_id":body["schedule_id"].as_str().unwrap()},
                    doc! {"$set":{"expiry":{"kind":"never"}}},
                )
                .await
                .unwrap();
            assert_eq!(f.run_refill(&body).await["issued"], "10");
            body["mode"] = json!("add");
            body["request_id"] = json!(Uuid::new_v4());
            let id = f.preview(&body).await;
            f.action(&id, "confirm").await;
            refills::TEST_PAYOUT_NOW
                .scope(Utc::now() + Duration::days(1), tick(&f.db, true, 50))
                .await
                .unwrap();
            let job = f.job(&id).await;
            assert_eq!(job["issued"], "0");
            assert_eq!(
                f.db.collection::<Document>("credit_grants")
                    .count_documents(doc! {"batch_id":&id})
                    .await
                    .unwrap(),
                0
            );
            if timing == ScheduleTiming::Calendar {
                assert_eq!(job["state"], "stale");
                assert_eq!(job["processed"], 0);
            } else {
                assert_eq!(job["state"], "completed");
                assert_eq!(job["skipped"], 1);
            }
        }
    })
    .await;
}

#[tokio::test]
async fn simultaneous_confirmations_start_one_job() {
    with_snapshot_history(async |f| {
        let body = f
            .schedule(ScheduleTiming::Calendar, &[f.person().await.0])
            .await;
        let id = f.preview(&body).await;
        let (a, b) = tokio::join!(f.action(&id, "confirm"), f.action(&id, "confirm"));
        assert_eq!(a, b);
        assert_eq!(a["state"], "running");
        assert_eq!(
            f.db.collection::<Document>("security_effect_intents")
                .count_documents(doc! {"event.event_type":"billing.refill.confirmed",
                "event.event_data.refill_id":&id})
                .await
                .unwrap(),
            1
        );
    })
    .await;
}

#[tokio::test]
async fn workers_share_a_cursor_and_finish_on_the_last_payment() {
    with_snapshot_history(async |f| {
        let users = [f.person().await.0, f.person().await.0];
        let body = f.schedule(ScheduleTiming::Calendar, &users).await;
        let id = f.preview(&body).await;
        f.action(&id, "confirm").await;
        let (a, b) = tokio::join!(
            refills::advance(&f.db, &id, 1),
            refills::advance(&f.db, &id, 1)
        );
        a.unwrap();
        b.unwrap();
        let done = f.job(&id).await;
        assert_eq!(done["processed"], 2);
        assert_eq!(done["issued"], done["maximum"]);
        assert_eq!(done["state"], "completed");
        tick(&f.db, true, 50).await.unwrap();
        for user in users {
            assert_eq!(
                f.db.collection::<Document>("credit_grants")
                    .count_documents(doc! {"recipient_user_id":user})
                    .await
                    .unwrap(),
                1
            );
        }
    })
    .await;
}
