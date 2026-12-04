use super::*;
use crate::{
    models::{
        billing_fx::*,
        credits::{Credits, SCALE},
    },
    services::billing::{bill, invoice_fx, invoice_pdf},
};
use bson::Document;
use lopdf::{Document as Pdf, Object, Stream, dictionary};
fn invoice(owner: &str) -> bill::UsageInvoice {
    bill::project_invoices(&serde_json::json!({"invoices":[{"lago_id":"invoice-2608","number":"INV-2608","issuing_date":"2026-11-01","currency":"USD","payment_status":"succeeded","invoice_type":"subscription","status":"finalized","customer":{"external_id":owner},"sub_total_excluding_taxes_amount_cents":1000,"taxes_amount_cents":90,"sub_total_including_taxes_amount_cents":1090,"prepaid_credit_amount_cents":1000,"total_due_amount_cents":0,"applied_taxes":[{"tax_code":"sg_gst_9","tax_name":"GST","tax_rate":"9","amount_cents":90}]}],"meta":{"total_count":1}}),owner).unwrap().invoices.remove(0)
}
fn rate() -> BillingFxRate {
    BillingFxRate {
        id: Uuid::new_v4().to_string(),
        base_currency: "USD".into(),
        quote_currency: "SGD".into(),
        rate: "1.345".parse().unwrap(),
        effective_date: "2026-11-01".into(),
        source: "Synthetic exact rate".into(),
        status: "active".into(),
        automatic: true,
        superseded_by_id: None,
        supersede_reason: None,
        created_at: chrono::DateTime::parse_from_rfc3339("2026-11-02T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc),
    }
}
fn snapshot() -> BillingInvoiceFxSnapshot {
    let i = invoice("owner");
    BillingInvoiceFxSnapshot {
        id: Uuid::new_v4().to_string(),
        lago_invoice_id: i.id.clone(),
        owner_id: "owner".into(),
        invoice_number: i.number.clone(),
        issuing_date: i.issuing_date.clone(),
        applied_sg_tax_codes: vec!["sg_gst_9".into()],
        current: invoice_fx::derive(&i, &rate()).unwrap(),
        history: vec![],
        revision: 1,
    }
}
#[test]
fn fx_exact_authoritative_amounts_strings_rounding_and_overflow() {
    let mut i = invoice("owner");
    let r = rate();
    let s = invoice_fx::derive(&i, &r).unwrap();
    assert_eq!(s.sgd.subtotal_cents, 1345);
    assert_eq!(s.sgd.tax_cents, 121);
    assert_eq!(s.sgd.total_cents, 1466);
    assert_eq!(
        s.sgd.prepaid_credits_applied_cents, 1345,
        "prepaid is authoritative, not total-due"
    );
    assert_eq!(s.sgd.amount_due_cents, 0);
    let dto = crate::handlers::billing::SgdInvoiceEquivalentResponse::from(s.sgd.clone());
    let json = serde_json::to_value(dto).unwrap();
    for key in [
        "subtotal_cents",
        "tax_cents",
        "rounding_adjustment_cents",
        "total_cents",
        "prepaid_credits_applied_cents",
        "amount_due_cents",
    ] {
        let text = json[key].as_str().unwrap();
        assert_eq!(text, text.parse::<i64>().unwrap().to_string());
    }
    let sum = s
        .sgd
        .subtotal_cents
        .checked_add(s.sgd.tax_cents)
        .unwrap()
        .checked_add(s.sgd.rounding_adjustment_cents)
        .unwrap();
    assert_eq!(sum, s.sgd.total_cents);
    i.tax_total = "-0.01".parse().unwrap();
    assert!(invoice_fx::derive(&i, &r).is_err());
    i = invoice("owner");
    i.total = Credits::from_whole(11);
    assert!(invoice_fx::derive(&i, &r).is_err());
    i = invoice("owner");
    i.subtotal = Credits::from_pico(crate::models::credits::MAX_PICO).unwrap();
    i.tax_total = Credits::ZERO;
    i.total = i.subtotal;
    i.prepaid_credits_applied = Credits::ZERO;
    assert!(invoice_fx::derive(&i, &r).is_err());
    i = invoice("owner");
    i.subtotal = Credits::from_pico(SCALE / 100).unwrap();
    i.tax_total = i.subtotal;
    i.total = i.subtotal.checked_add(i.tax_total).unwrap();
    i.prepaid_credits_applied = Credits::ZERO;
    let mut half = r;
    half.rate = "1.5".parse().unwrap();
    let s = invoice_fx::derive(&i, &half).unwrap();
    assert_eq!(s.sgd.rounding_adjustment_cents, -1);
    let mut large = invoice("owner");
    large.subtotal = "92233720368547758.07".parse().unwrap();
    large.tax_total = Credits::ZERO;
    large.total = large.subtotal;
    large.prepaid_credits_applied = Credits::ZERO;
    let mut one = rate();
    one.rate = Credits::from_whole(1);
    let large_sgd = invoice_fx::derive(&large, &one).unwrap().sgd;
    assert_eq!(large_sgd.total_cents, i64::MAX);
    assert_eq!(
        serde_json::to_value(
            crate::handlers::billing::SgdInvoiceEquivalentResponse::from(large_sgd)
        )
        .unwrap()["total_cents"],
        "9223372036854775807"
    );
    let c = test_app_config();
    assert!(invoice_fx::applicable(&i, &c));
    i.taxes[0].code = "non_sg".into();
    assert!(!invoice_fx::applicable(&i, &c));
    i.taxes[0].code = "sg_gst_9".into();
    i.taxes[0].amount = Credits::ZERO;
    assert!(!invoice_fx::applicable(&i, &c));
}
#[tokio::test]
async fn fx_snapshot_cutoff_backfill_stability_and_explicit_history() {
    let db = crate::test_utils::connect_transaction_test_database("b2608fx").await;
    db.collection::<Document>(SNAPSHOTS)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"lago_invoice_id":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await
        .unwrap();
    let owner = insert_owner(&db).await;
    let i = invoice(&owner);
    let r = rate();
    db.collection::<BillingFxRate>(RATES)
        .insert_one(&r)
        .await
        .unwrap();
    let c = test_app_config();
    let first = invoice_fx::snapshot(&db, &owner, &i, &c)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.current.fx_rate_id, r.id);
    let mut newer = r.clone();
    newer.id = Uuid::new_v4().to_string();
    newer.effective_date = "2026-10-31".into();
    newer.created_at = Utc::now();
    newer.rate = "2".parse().unwrap();
    db.collection::<BillingFxRate>(RATES)
        .insert_one(&newer)
        .await
        .unwrap();
    let mut unseen = invoice(&owner);
    unseen.id = "invoice-unseen".into();
    let second = invoice_fx::snapshot(&db, &owner, &unseen, &c)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.current.fx_rate_id, r.id);
    let mut pending = invoice(&owner);
    pending.id = "pending-cutoff".into();
    pending.issuing_date = Utc::now().format("%Y-%m-%d").to_string();
    assert!(
        invoice_fx::snapshot(&db, &owner, &pending, &c)
            .await
            .unwrap()
            .is_none()
    );
    let mut missing = invoice(&owner);
    missing.id = "missing-fx".into();
    missing.issuing_date = "2026-01-01".into();
    assert!(
        invoice_fx::snapshot(&db, &owner, &missing, &c)
            .await
            .unwrap()
            .is_none()
    );
    let again = invoice_fx::snapshot(&db, &owner, &i, &c)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.current.sgd, first.current.sgd);
}
fn pdf(object_stream: bool) -> Vec<u8> {
    let mut doc = Pdf::with_version(if object_stream { "1.5" } else { "1.4" });
    let pages = doc.new_object_id();
    let font =
        doc.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"});
    let content = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 50 750 Td (Original invoice preserved) Tj ET".to_vec(),
    ));
    let page=doc.add_object(dictionary!{"Type"=>"Page","Parent"=>pages,"MediaBox"=>vec![0.into(),0.into(),595.into(),842.into()],"Resources"=>dictionary!{"Font"=>dictionary!{"F1"=>font}},"Contents"=>content});
    doc.objects.insert(
        pages,
        dictionary! {"Type"=>"Pages","Kids"=>vec![Object::Reference(page)],"Count"=>1}.into(),
    );
    let root = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages});
    doc.trailer.set("Root", root);
    let mut bytes = vec![];
    if object_stream {
        doc.save_with_options(
            &mut bytes,
            lopdf::SaveOptions {
                use_object_streams: true,
                ..Default::default()
            },
        )
        .unwrap();
    } else {
        doc.save_to(&mut bytes).unwrap();
    }
    bytes
}
#[test]
fn pdf_incremental_preserves_prefix_classic_and_object_streams_and_text() {
    for modern in [false, true] {
        let original = pdf(modern);
        let out = invoice_pdf::append(original.clone(), &snapshot()).unwrap();
        assert!(out.starts_with(&original));
        let loaded = Pdf::load_mem(&out).unwrap();
        assert_eq!(loaded.get_pages().len(), 2);
        let text = loaded.extract_text(&[1, 2]).unwrap();
        assert!(text.contains("Original invoice preserved"));
        assert!(text.contains("SGD Equivalent Summary"));
        assert!(text.contains("13.45"));
        assert!(text.contains("Amount due: USD 0 | SGD 0.00"));
        assert!(!text.contains("Buyer"));
    }
}
#[tokio::test]
async fn pdf_fetch_redirects_validate_every_origin_bound_hops_and_send_no_credentials() {
    use axum::http::HeaderMap;
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let storage = Router::new().route(
        "/invoice",
        get(move |headers: HeaderMap| {
            let hits = seen.clone();
            async move {
                assert!(!headers.contains_key("authorization"));
                assert!(!headers.contains_key("cookie"));
                hits.fetch_add(1, Ordering::SeqCst);
                pdf(false)
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let storage_addr = listener.local_addr().unwrap();
    let storage_task = tokio::spawn(async move { axum::serve(listener, storage).await.unwrap() });
    let target = format!("http://{storage_addr}/invoice?synthetic_signature=private");
    let location = target.clone();
    let router = Router::new()
        .route(
            "/ok",
            get(|h: HeaderMap| async move {
                assert!(!h.contains_key("authorization"));
                assert!(!h.contains_key("cookie"));
                pdf(false)
            }),
        )
        .route(
            "/relative",
            get(|| async { axum::response::Redirect::temporary("/ok") }),
        )
        .route(
            "/storage",
            get(move |h: HeaderMap| {
                let location = location.clone();
                async move {
                    assert!(!h.contains_key("authorization"));
                    assert!(!h.contains_key("cookie"));
                    axum::response::Redirect::temporary(&location)
                }
            }),
        )
        .route(
            "/loop",
            get(|| async { axum::response::Redirect::temporary("/loop") }),
        )
        .route("/missing", get(|| async { StatusCode::FOUND }))
        .route(
            "/invalid",
            get(|| async { (StatusCode::FOUND, [("location", "http://[")]) }),
        )
        .route(
            "/unsupported",
            get(|| async { (StatusCode::MULTIPLE_CHOICES, [("location", "/ok")]) }),
        )
        .route("/bad", get(|| async { "not PDF" }))
        .route(
            "/oversize",
            get(|| async { vec![b'X'; 10 * 1024 * 1024 + 1] }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut c = test_app_config();
    c.lago_api_url = Some(format!("http://{addr}/api/v1"));
    assert!(
        invoice_pdf::fetch(&format!("http://{addr}/relative"), &c)
            .await
            .is_ok()
    );
    assert!(
        invoice_pdf::fetch(&format!("http://{addr}/storage"), &c)
            .await
            .is_err()
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "foreign target rejected before contact"
    );
    c.lago_file_origin_allowlist = vec![format!("http://{storage_addr}")];
    assert!(
        invoice_pdf::fetch(&format!("http://{addr}/storage"), &c)
            .await
            .is_ok()
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    for path in [
        "loop",
        "missing",
        "invalid",
        "unsupported",
        "bad",
        "oversize",
    ] {
        assert!(
            invoice_pdf::fetch(&format!("http://{addr}/{path}"), &c)
                .await
                .is_err(),
            "{path}"
        );
    }
    for raw in [
        format!("http://user:password@{addr}/ok"),
        format!("http://{addr}/ok#fragment"),
        "https://evil.example/a.pdf".into(),
    ] {
        assert!(invoice_pdf::allowed_url(&raw, &c).is_err());
    }
    task.abort();
    storage_task.abort();
}

#[test]
fn pdf_understated_xref_high_water_preserves_original_objects() {
    for modern in [false, true] {
        let original = pdf(modern);
        let mut loaded = Pdf::load_mem(&original).unwrap();
        loaded.max_id = 1; // exercise loaded object high water separately from the declared max
        let highest = loaded.objects.keys().map(|id| id.0).max().unwrap();
        assert!(highest > 1);
        let before = Pdf::load_mem(&original).unwrap();
        let root = before.trailer.get(b"Root").unwrap().as_reference().unwrap();
        let pages = before
            .get_object(root)
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"Pages")
            .unwrap()
            .as_reference()
            .unwrap();
        let out = invoice_pdf::append(original.clone(), &snapshot()).unwrap();
        assert!(out.starts_with(&original));
        let after = Pdf::load_mem(&out).unwrap();
        for (id, object) in &before.objects {
            if *id != pages {
                assert_eq!(
                    after.objects.get(id),
                    Some(object),
                    "original object {id:?}"
                );
            }
        }
    }
    // An xref entry points to a higher header-parsed ID than its own number.
    // The font reference follows the header; all replacements preserve byte offsets.
    let mut understated = pdf(false);
    for (from, to) in [
        (b"2 0 obj".as_slice(), b"9 0 obj".as_slice()),
        (b"/F1 2 0 R".as_slice(), b"/F1 9 0 R".as_slice()),
    ] {
        let positions: Vec<_> = understated
            .windows(from.len())
            .enumerate()
            .filter_map(|(i, w)| (w == from).then_some(i))
            .collect();
        assert!(!positions.is_empty());
        for i in positions {
            understated[i..i + from.len()].copy_from_slice(to);
        }
    }
    let parsed = Pdf::load_mem(&understated).unwrap();
    assert!(parsed.objects.keys().any(|id| id.0 > parsed.max_id));
    let out = invoice_pdf::append(understated.clone(), &snapshot()).unwrap();
    assert!(out.starts_with(&understated));
    let read = Pdf::load_mem(&out).unwrap();
    assert_eq!(read.get_pages().len(), 2);
    assert!(
        read.extract_text(&[1, 2])
            .unwrap()
            .contains("Original invoice preserved")
    );
}

#[tokio::test]
async fn fx_audited_supersede_rederive_preserves_history_and_original_lazy_policy() {
    let db = crate::test_utils::connect_transaction_test_database("b2608corr").await;
    let owner = insert_owner(&db).await;
    let r = rate();
    db.collection::<BillingFxRate>(RATES)
        .insert_one(&r)
        .await
        .unwrap();
    let state = billing_route_state(db.clone(), Arc::new(FakeLago::default()), 0);
    let actor = crate::services::audit_service::AuditActor::from_auth_user(
        &crate::test_utils::test_auth_user(&owner),
    );
    let i = invoice(&owner);
    let c = test_app_config();
    let first = invoice_fx::snapshot(&db, &owner, &i, &c)
        .await
        .unwrap()
        .unwrap();
    let replacement = invoice_fx::supersede(
        &db,
        &r.id,
        invoice_fx::SupersedeRate {
            rate_decimal: "1.4".into(),
            reason: "Synthetic correction".into(),
        },
        &actor,
        state.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    assert_eq!(
        replacement.affected_snapshot_invoice_ids,
        vec![i.id.clone()]
    );
    assert!(!replacement.replacement_rate.automatic);
    let mut unviewed = invoice(&owner);
    unviewed.id = "unviewed-original".into();
    assert_eq!(
        invoice_fx::snapshot(&db, &owner, &unviewed, &c)
            .await
            .unwrap()
            .unwrap()
            .current
            .fx_rate_id,
        r.id
    );
    let raw = serde_json::json!({"lago_id":i.id,"number":i.number,"issuing_date":i.issuing_date,"currency":"USD","payment_status":"succeeded","invoice_type":"subscription","status":"finalized","customer":{"external_id":owner},"sub_total_excluding_taxes_amount_cents":1000,"taxes_amount_cents":90,"sub_total_including_taxes_amount_cents":1090,"prepaid_credit_amount_cents":1000,"total_due_amount_cents":0,"applied_taxes":[{"tax_code":"sg_gst_9","tax_name":"GST","tax_rate":"9","amount_cents":90}]});
    let lago = FakeLago {
        invoice_data: Some(serde_json::json!({"invoices":[raw],"meta":{"total_count":1}})),
        ..Default::default()
    };
    invoice_fx::rederive(
        &db,
        &lago,
        &c,
        invoice_fx::Rederive {
            lago_invoice_ids: vec![i.id.clone()],
            fx_rate_id: replacement.replacement_rate.id.clone(),
            reason: "Explicit synthetic correction".into(),
        },
        &actor,
        state.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    let corrected = db
        .collection::<BillingInvoiceFxSnapshot>(SNAPSHOTS)
        .find_one(doc! {"lago_invoice_id":&i.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(corrected.revision, 2);
    assert_eq!(corrected.history.len(), 1);
    assert_eq!(corrected.history[0].sgd, first.current.sgd);
    assert_eq!(
        corrected.current.fx_rate_id,
        replacement.replacement_rate.id
    );
    assert_eq!(
        db.collection::<Document>(AUDIT_LOG)
            .count_documents(doc! {"event_type":"billing_invoice_fx_rederived"})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn pdf_worker_protocol_preserves_original_and_bounds_parse_failure() {
    let original = pdf(true);
    let rendered = invoice_pdf::render(original.clone(), snapshot())
        .await
        .unwrap();
    assert!(rendered.starts_with(&original));
    assert_eq!(Pdf::load_mem(&rendered).unwrap().get_pages().len(), 2);
    assert!(
        invoice_pdf::render(b"%PDF-broken".to_vec(), snapshot())
            .await
            .is_err()
    );
}

fn raw_invoice(owner: &str, id: &str) -> serde_json::Value {
    serde_json::json!({"lago_id":id,"number":id,"issuing_date":"2026-11-01","currency":"USD","payment_status":"succeeded","invoice_type":"subscription","status":"finalized","customer":{"external_id":owner},"sub_total_excluding_taxes_amount_cents":1000,"taxes_amount_cents":90,"sub_total_including_taxes_amount_cents":1090,"prepaid_credit_amount_cents":1000,"total_due_amount_cents":0,"applied_taxes":[{"tax_code":"sg_gst_9","tax_name":"GST","tax_rate":"9","amount_cents":90},{"tax_code":"non_sg","tax_name":"Other","tax_rate":"1","amount_cents":1}]})
}
#[tokio::test]
async fn fx_invoice_list_degrades_invalid_date_and_amounts_per_invoice() {
    use crate::handlers::billing::{self, BillQuery};
    use axum::extract::{Query, State};
    let db = crate::test_utils::connect_transaction_test_database("b2608degrade").await;
    let owner = insert_owner(&db).await;
    db.collection::<BillingFxRate>(RATES)
        .insert_one(rate())
        .await
        .unwrap();
    let good = raw_invoice(&owner, "good");
    let mut bad_amount = raw_invoice(&owner, "bad-amount");
    bad_amount["sub_total_including_taxes_amount_cents"] = serde_json::json!(1091);
    let mut bad_date = raw_invoice(&owner, "bad-date");
    bad_date["issuing_date"] = serde_json::json!("invalid");
    let lago = Arc::new(FakeLago {
        invoice_data: Some(
            serde_json::json!({"invoices":[good,bad_amount,bad_date],"meta":{"total_count":3}}),
        ),
        ..Default::default()
    });
    let state = billing_route_state(db.clone(), lago, 0);
    state.billing.ensure_wallet(&owner).await.unwrap();
    let response = billing::list_invoices(
        State(state),
        crate::test_utils::test_auth_user(&owner),
        Query(BillQuery::default()),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(response.invoices.len(), 3);
    assert!(response.invoices[0].sgd_equivalent.is_some());
    assert!(response.invoices[1].sgd_equivalent.is_none());
    assert!(response.invoices[2].sgd_equivalent.is_none());
    assert_eq!(
        response.invoices[1].total,
        "10.91".parse::<Credits>().unwrap()
    );
}
#[tokio::test]
async fn fx_rederive_prevalidates_batch_and_rolls_back_late_conflicts() {
    let db = crate::test_utils::connect_transaction_test_database("b2608batch").await;
    let owner = insert_owner(&db).await;
    let r = rate();
    db.collection::<BillingFxRate>(RATES)
        .insert_one(&r)
        .await
        .unwrap();
    let mut bad = raw_invoice(&owner, "bad");
    bad["sub_total_including_taxes_amount_cents"] = serde_json::json!(1091);
    let lago = FakeLago {
        invoice_data: Some(
            serde_json::json!({"invoices":[raw_invoice(&owner,"first"),bad,raw_invoice(&owner,"second")],"meta":{"total_count":3}}),
        ),
        ..Default::default()
    };
    let state = billing_route_state(db.clone(), Arc::new(FakeLago::default()), 0);
    let actor = crate::services::audit_service::AuditActor::from_auth_user(
        &crate::test_utils::test_auth_user(&owner),
    );
    let input = |ids: Vec<&str>| invoice_fx::Rederive {
        lago_invoice_ids: ids.into_iter().map(str::to_owned).collect(),
        fx_rate_id: r.id.clone(),
        reason: "Synthetic batch".into(),
    };
    assert!(
        invoice_fx::rederive(
            &db,
            &lago,
            &test_app_config(),
            input(vec!["first", "bad"]),
            &actor,
            state.audit_chain_hmac_key.as_slice()
        )
        .await
        .is_err()
    );
    assert_eq!(
        db.collection::<Document>(SNAPSHOTS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        db.collection::<Document>(AUDIT_LOG)
            .count_documents(doc! {"event_type":"billing_invoice_fx_rederived"})
            .await
            .unwrap(),
        0
    );
    let ids = invoice_fx::rederive(
        &db,
        &lago,
        &test_app_config(),
        input(vec!["first", "second"]),
        &actor,
        state.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    assert_eq!(ids, vec!["first", "second"]);
    let first = db
        .collection::<BillingInvoiceFxSnapshot>(SNAPSHOTS)
        .find_one(doc! {"lago_invoice_id":"first"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.applied_sg_tax_codes, vec!["sg_gst_9"]);
    let mut second = db
        .collection::<BillingInvoiceFxSnapshot>(SNAPSHOTS)
        .find_one(doc! {"lago_invoice_id":"second"})
        .await
        .unwrap()
        .unwrap();
    second.history = vec![second.current.clone(); 100];
    db.collection::<BillingInvoiceFxSnapshot>(SNAPSHOTS)
        .replace_one(doc! {"lago_invoice_id":"second"}, second)
        .await
        .unwrap();
    assert!(
        invoice_fx::rederive(
            &db,
            &lago,
            &test_app_config(),
            input(vec!["first", "second"]),
            &actor,
            state.audit_chain_hmac_key.as_slice()
        )
        .await
        .is_err()
    );
    assert_eq!(
        db.collection::<BillingInvoiceFxSnapshot>(SNAPSHOTS)
            .find_one(doc! {"lago_invoice_id":"first"})
            .await
            .unwrap()
            .unwrap()
            .revision,
        1,
        "late conflict rolls back first correction"
    );
    assert_eq!(
        db.collection::<Document>(AUDIT_LOG)
            .count_documents(doc! {"event_type":"billing_invoice_fx_rederived"})
            .await
            .unwrap(),
        2
    );
}

#[tokio::test]
async fn pdf_route_failure_classes_share_typed_unavailability_and_db_errors_propagate() {
    use crate::handlers::billing::{self, BillQuery};
    use axum::extract::{Path, Query, State};
    let db = crate::test_utils::connect_transaction_test_database("b2608pdferror").await;
    let owner = insert_owner(&db).await;
    db.collection::<BillingFxRate>(RATES)
        .insert_one(rate())
        .await
        .unwrap();
    let router = Router::new().route("/broken", get(|| async { b"%PDF-broken".to_vec() }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    for stage in [
        "detail", "decode", "download", "missing", "amount", "date", "fetch", "render",
    ] {
        let mut raw = raw_invoice(&owner, stage);
        if stage == "decode" {
            raw.as_object_mut()
                .unwrap()
                .remove("sub_total_excluding_taxes_amount_cents");
        }
        if stage == "amount" {
            raw["sub_total_including_taxes_amount_cents"] = serde_json::json!(1091);
        }
        if stage == "date" {
            raw["issuing_date"] = serde_json::json!("invalid");
        }
        let lago = Arc::new(FakeLago {
            invoice_data: Some(serde_json::json!({"invoices":[raw],"meta":{"total_count":1}})),
            pdf_test_detail_failure: stage == "detail",
            pdf_test_download_failure: stage == "download",
            pdf_test_url: Some(if stage == "missing" {
                None
            } else {
                Some(format!("http://{addr}/broken"))
            }),
            ..Default::default()
        });
        let mut state = billing_route_state(db.clone(), lago, 0);
        let mut config = state.config.clone();
        config.lago_api_url = if stage == "fetch" {
            None
        } else {
            Some(format!("http://{addr}"))
        };
        state.config = config;
        let error = billing::invoice_pdf(
            State(state),
            crate::test_utils::test_auth_user(&owner),
            Path(stage.into()),
            Query(BillQuery::default()),
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.status_code(),
            StatusCode::SERVICE_UNAVAILABLE,
            "{stage}"
        );
        assert_eq!(error.error_code(), 11310, "{stage}");
        assert_eq!(error.error_key(), "invoice_pdf_unavailable", "{stage}");
        assert_eq!(
            error.to_string(),
            "Invoice PDF is temporarily unavailable. Retry or download the original invoice."
        );
    }
    let lago = Arc::new(FakeLago {
        invoice_data: Some(
            serde_json::json!({"invoices":[raw_invoice(&owner,"database")],"meta":{"total_count":1}}),
        ),
        ..Default::default()
    });
    let state = billing_route_state(db.clone(), lago, 0);
    db.collection::<Document>(SNAPSHOTS)
        .insert_one(doc! {"owner_id":&owner,"lago_invoice_id":"database","current":0})
        .await
        .unwrap();
    let error = billing::invoice_pdf(
        State(state),
        crate::test_utils::test_auth_user(&owner),
        Path("database".into()),
        Query(BillQuery::default()),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AppError::DatabaseError(_)));
    assert_eq!(error.status_code(), StatusCode::INTERNAL_SERVER_ERROR);
    task.abort();
}
