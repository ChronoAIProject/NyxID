use super::Registry;
use wiremock::{
    Mock, ResponseTemplate,
    matchers::{method, path},
};

const CHILD_CASE: &str = "NYXID_RUNTIME_CHAIN_DIAGNOSTIC_CASE";
const SENTINELS: [(&str, &str); 2] = [
    ("x-test-marker-first", "inert-registry-marker-first-81"),
    ("x-test-marker-second", "inert-registry-marker-second-92"),
];

#[tokio::test]
async fn registry_failure_diagnostics_are_redacted() {
    if let Ok(case) = std::env::var(CHILD_CASE) {
        run_failure_case(&case).await;
        panic!("diagnostic assertion did not fail");
    }

    // An isolated test process captures the panic hook, server drop diagnostics,
    // and debug-level Wiremock logging without changing the suite's logger.
    let name = concat!(
        module_path!(),
        "::registry_failure_diagnostics_are_redacted"
    );
    let (_, name) = name.split_once("::").unwrap();
    for (case, failure, expected) in [
        ("count", "unexpected publication request count", "right: 2"),
        ("route", "unexpected registry request count", "right: 0"),
    ] {
        let output = tokio::process::Command::new(std::env::current_exe().unwrap())
            .env(CHILD_CASE, case)
            .args(["--exact", name, "--test-threads=1", "--nocapture"])
            .output()
            .await
            .unwrap();
        assert!(
            !output.status.success(),
            "expected a controlled assertion failure"
        );
        let captured = [output.stdout, output.stderr].concat();
        let diagnostics = String::from_utf8_lossy(&captured);
        assert!(
            diagnostics.contains("registry diagnostic debug enabled"),
            "debug capture missing"
        );
        assert!(
            diagnostics.contains("Handling request."),
            "Wiremock debug capture missing"
        );
        assert!(
            diagnostics.contains(failure),
            "expected assertion label missing"
        );
        assert!(
            diagnostics.contains("left: 1") && diagnostics.contains(expected),
            "expected numeric assertion data missing"
        );
        for (_, sentinel) in SENTINELS {
            assert!(
                !diagnostics.contains(sentinel),
                "sentinel appeared in captured diagnostics"
            );
        }
    }
}

async fn run_failure_case(case: &str) {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .try_init()
        .unwrap();
    tracing::debug!("registry diagnostic debug enabled");
    let registry = Registry::new().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/skills"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&registry.server)
        .await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = match case {
        "count" => client.post(format!("{}/api/v1/skills", registry.server.uri())),
        "route" => client.get(format!("{}/unregistered", registry.server.uri())),
        _ => panic!("unknown diagnostic case"),
    };
    let request = SENTINELS.iter().fold(request, |request, (name, value)| {
        request.header(*name, *value)
    });
    let status = request.send().await.unwrap().status();
    match case {
        "count" => {
            assert_eq!(status.as_u16(), 200);
            registry.assert_no_unexpected_requests();
            registry.assert_publication_count("POST", "unused", 2).await;
        }
        "route" => {
            assert_eq!(status.as_u16(), 404);
            registry.assert_no_unexpected_requests();
        }
        _ => unreachable!(),
    }
}
