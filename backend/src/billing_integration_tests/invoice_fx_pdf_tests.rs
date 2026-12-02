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
async fn pdf_fetch_exact_origin_no_redirect_magic_and_bound() {
    let redirect = Arc::new(AtomicUsize::new(0));
    let seen = redirect.clone();
    let router = Router::new()
        .route("/ok", get(|| async { pdf(false) }))
        .route(
            "/redirect",
            get(|| async { axum::response::Redirect::temporary("/forbidden") }),
        )
        .route(
            "/forbidden",
            get(move || {
                let x = seen.clone();
                async move {
                    x.fetch_add(1, Ordering::SeqCst);
                    pdf(false)
                }
            }),
        )
        .route("/bad", get(|| async { "not a PDF" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut c = test_app_config();
    c.lago_api_url = Some(format!("http://{addr}/api/v1"));
    assert!(
        invoice_pdf::fetch(&format!("http://{addr}/ok"), &c)
            .await
            .is_ok()
    );
    assert!(
        invoice_pdf::fetch(&format!("http://{addr}/redirect"), &c)
            .await
            .is_err()
    );
    assert_eq!(redirect.load(Ordering::SeqCst), 0);
    assert!(
        invoice_pdf::fetch(&format!("http://{addr}/bad"), &c)
            .await
            .is_err()
    );
    assert!(invoice_pdf::allowed_url("http://evil.example/a.pdf", &c).is_err());
    task.abort();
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
