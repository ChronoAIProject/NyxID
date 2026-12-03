//! Real-listener qualification of the full server_main app in a separate process.
//! The normal CI journey uses only local fixtures. An explicitly supplied CLI
//! adds the actual binary transport to local qualification.
use futures::TryStreamExt;
use mongodb::bson::{Document, doc};
use std::os::unix::fs::PermissionsExt;
use zeroize::Zeroizing;

#[tokio::test]
async fn apex_full_app_live_http_journey() {
    let db = crate::test_utils::connect_transaction_test_database("apex_full_app_live").await;
    let mut url = url::Url::parse(
        &std::env::var("NYXID_TEST_DATABASE_URL")
            .unwrap_or_else(|_| "mongodb://127.0.0.1:27017/?directConnection=true".into()),
    )
    .unwrap();
    url.set_path(&format!("/{}", db.name()));
    let base = std::path::Path::new("/tmp/nyxid-apex3169-e2e");
    std::fs::create_dir_all(base).unwrap();
    std::fs::set_permissions(base, std::fs::Permissions::from_mode(0o700)).unwrap();
    let directory = tempfile::Builder::new()
        .prefix("ci-layer-b-")
        .tempdir_in(base)
        .unwrap();
    let mut command = tokio::process::Command::new("python3");
    command
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../scripts/test-apex-live-e2e.py"
        ))
        .args(["--layer", "b", "--test-server", "--server"])
        .arg(std::env::current_exe().unwrap())
        .arg("--database-url")
        .arg(url.as_str())
        .arg("--root")
        .arg(directory.path())
        .arg("--expected-commit")
        .arg(env!("NYXID_GIT_HASH"))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .kill_on_drop(true);
    if let Some(cli) = std::env::var_os("NYXID_APEX_E2E_CLI") {
        command.arg("--cli").arg(cli);
    }
    let output = command.output().await.unwrap();
    assert!(
        output.status.success(),
        "Full-app local journey failed; stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let canary_path = directory.path().join("private-canaries.json");
    let canaries: Zeroizing<Vec<String>> =
        Zeroizing::new(serde_json::from_slice(&std::fs::read(&canary_path).unwrap()).unwrap());
    let rows: Vec<Document> = db
        .collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
        .find(doc! {})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert!(!rows.is_empty(), "Live app must produce real audit rows");
    let audit = Zeroizing::new(serde_json::to_string(&rows).unwrap());
    for canary in canaries.iter() {
        assert!(
            !audit.contains(canary),
            "Private signing material reached a raw audit row"
        );
    }
    std::fs::remove_file(canary_path).unwrap();
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(directory.path().join("report.json")).unwrap())
            .unwrap();
    assert_eq!(report["passed"], true);
    println!(
        "full_app_live_report={} raw_audit_rows={} private_canary_hits=0",
        report,
        rows.len(),
    );
    // Local qualification retains only the non-secret evidence when requested.
    if let Some(destination) = std::env::var_os("NYXID_APEX_E2E_REPORT") {
        std::fs::write(destination, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    }
    crate::test_utils::drop_test_database(&db).await;
}
