use std::{collections::BTreeSet, fs, path::Path};

use serde::Deserialize;

use super::{Error, contract, statement};

pub(in crate::services::billing) const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/sandbox-usage-golden"
);

#[test]
fn golden_manifest_covers_every_fixture() {
    let root = Path::new(FIXTURES);
    let manifest =
        fs::read_to_string(root.join("SHA256SUMS")).expect("read golden checksum manifest");
    assert_eq!(
        contract::digest(manifest.as_bytes()),
        "90baf58c689f57aa915b850100f1126fc615697ea07d94fa3d3bbc05bb454385",
    );
    let mut files = BTreeSet::new();
    for line in manifest.lines() {
        let (digest, name) = line
            .split_once("  ")
            .expect("SHA-256 followed by a filename");
        assert_eq!(
            Path::new(name).file_name().and_then(|part| part.to_str()),
            Some(name)
        );
        assert!(
            files.insert(name.to_owned()),
            "duplicate checksum for {name}"
        );
        let bytes =
            fs::read(root.join(name)).unwrap_or_else(|error| panic!("read {name}: {error}"));
        assert_eq!(contract::digest(&bytes), digest, "checksum for {name}");
    }
    let on_disk: BTreeSet<_> = fs::read_dir(root)
        .expect("list golden fixtures")
        .map(|entry| {
            let entry = entry.expect("read golden directory entry");
            assert!(entry.file_type().expect("read golden entry type").is_file());
            entry
                .file_name()
                .into_string()
                .expect("UTF-8 golden filename")
        })
        .filter(|name| name != "SHA256SUMS")
        .collect();
    assert!(files.contains("CASES.json"));
    assert_eq!(files, on_disk);
}

#[derive(Deserialize)]
struct ScenarioInventory {
    cases: Vec<Scenario>,
}

#[derive(Deserialize)]
struct Scenario {
    id: String,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Step {
    Http {
        method: String,
        path: String,
        expected_status: u16,
        request_body_file: Option<String>,
    },
    #[serde(other)]
    Other,
}

#[test]
fn golden_request_bodies_match_the_raw_parsers() {
    let root = Path::new(FIXTURES);
    let bytes = fs::read(root.join("CASES.json")).expect("read golden scenario inventory");
    let inventory: ScenarioInventory = serde_json::from_slice(&bytes).expect("decode scenarios");
    let mut covered = BTreeSet::new();
    for scenario in inventory.cases {
        for step in scenario.steps {
            let Step::Http {
                method,
                path,
                expected_status,
                request_body_file: Some(file),
            } = step
            else {
                continue;
            };
            // A collision requires a valid body followed by a failure in storage.
            if method != "POST" || !matches!(expected_status, 200 | 201 | 400 | 409 | 413 | 422) {
                continue;
            }
            let parse = match path.as_str() {
                "/api/v1/billing/sandboxes/usage-events" => {
                    |body: &[u8]| contract::parse_event(body).map(drop)
                }
                "/api/v1/billing/sandboxes/usage-completeness" => {
                    |body: &[u8]| statement::parse(body).map(drop)
                }
                _ => continue,
            };
            let body =
                fs::read(root.join(&file)).unwrap_or_else(|error| panic!("read {file}: {error}"));
            let outcome = parse(&body);
            assert!(
                matches!(
                    (expected_status, &outcome),
                    (200 | 201 | 409, Ok(()))
                        | (400, Err(Error::Invalid))
                        | (413, Err(Error::TooLarge))
                        | (422, Err(Error::Unsupported))
                ),
                "{}: {file} expected HTTP {expected_status}, parser returned {outcome:?}",
                scenario.id
            );
            covered.insert((path, expected_status));
        }
    }
    for route in ["usage-events", "usage-completeness"] {
        let path = format!("/api/v1/billing/sandboxes/{route}");
        for status in [201, 400, 413, 422] {
            assert!(
                covered.contains(&(path.clone(), status)),
                "{path} HTTP {status}"
            );
        }
    }
}

tokio::task_local! {
    pub(in crate::services::billing) static CLOCK: std::cell::Cell<i64>;
    pub(in crate::services::billing) static OWNER_MAPPING: std::cell::RefCell<Option<(contract::Owner, String)>>;
    pub(in crate::services::billing) static CURSOR_PAGE_SIZE: usize;
}

#[test]
fn completeness_source_intervals_require_whole_seconds() {
    let bytes = fs::read(Path::new(FIXTURES).join("c3-allocated-statement.json")).unwrap();
    let original: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    statement::parse(&bytes).unwrap();
    for path in [
        "/capture_through_ms",
        "/scope/start_ms",
        "/scope/end_ms",
        "/timeline/0/interval/start_ms",
        "/timeline/0/interval/end_ms",
        "/contributions/0/interval/start_ms",
        "/contributions/0/interval/end_ms",
    ] {
        let mut case = original.clone();
        let field = case.pointer_mut(path).unwrap();
        let fractional = field.as_str().unwrap().parse::<u64>().unwrap() + 1;
        *field = serde_json::json!(fractional.to_string());
        assert!(
            matches!(
                statement::parse(&serde_json::to_vec(&case).unwrap()),
                Err(Error::Invalid)
            ),
            "{path}"
        );
    }
}
