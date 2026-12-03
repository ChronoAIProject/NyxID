//! Human-operated Learn curation; source reads remain anonymous on the server.
use crate::{
    api::ApiClient,
    cli::{AuthArgs, OutputFormat},
};
use anyhow::{Context, Result, bail};
use clap::Subcommand;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf};

const PATH: &str = "/admin/assistant/skill-templates";

#[derive(Subcommand)]
pub enum Commands {
    /// List live and staged catalog revisions and reconciliation state
    List {
        #[command(flatten)]
        auth: AuthArgs,
    },
    /// Show one catalog entry with its source provenance
    Show {
        slug: String,
        #[command(flatten)]
        auth: AuthArgs,
    },
    /// Verify and compare an exact anonymous public Ornn source
    Preview {
        slug: String,
        #[arg(long)]
        kind: String,
        #[arg(long)]
        id: String,
        #[arg(long)]
        version: String,
        #[command(flatten)]
        auth: AuthArgs,
    },
    /// Create a draft or stage a published entry using a JSON/YAML review file
    Set {
        slug: String,
        #[arg(long)]
        file: PathBuf,
        #[arg(long)]
        expect_instructions_sha256: Option<String>,
        #[arg(long)]
        expect_direct_member: Vec<String>,
        #[arg(long,value_parser=super::admin_assistant::parse_skill)]
        expect_member_version: Vec<String>,
        #[command(flatten)]
        auth: AuthArgs,
    },
    /// Atomically publish a verified and explicitly reviewed revision
    Publish {
        slug: String,
        #[command(flatten)]
        auth: AuthArgs,
    },
    /// Retire an entry while preserving already launched threads
    Retire {
        slug: String,
        #[command(flatten)]
        auth: AuthArgs,
    },
    /// Reconcile one slug, or all entries when no slug is supplied
    Reconcile {
        slug: Option<String>,
        #[command(flatten)]
        auth: AuthArgs,
    },
}

fn slug(value: &str) -> Result<()> {
    if !(2..=64).contains(&value.len())
        || !value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        || !value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        bail!("Use a catalog slug containing lowercase letters, numbers and hyphens");
    }
    Ok(())
}
async fn current(api: &mut ApiClient, slug: &str) -> Result<Option<Value>> {
    let list: Value = api.get(PATH).await?;
    Ok(list["items"]
        .as_array()
        .context("Server omitted catalog entries")?
        .iter()
        .find(|entry| entry["slug"] == slug)
        .cloned())
}
fn revision(entry: Option<&Value>) -> Result<i64> {
    entry.map_or(Ok(0), |entry| {
        entry["revision"]
            .as_i64()
            .context("Server omitted catalog revision")
    })
}
fn display(value: Value, output: OutputFormat) -> Result<()> {
    if matches!(output, OutputFormat::Json) {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else if let Some(entries) = value["items"].as_array() {
        for entry in entries {
            println!(
                "{} · {} · revision {} · {} / {}",
                entry["slug"].as_str().unwrap_or("-"),
                entry["status"].as_str().unwrap_or("-"),
                entry["revision"],
                entry["reconcile"]["mechanical"]["state"]
                    .as_str()
                    .unwrap_or("never"),
                entry["reconcile"]["editorial"]["state"]
                    .as_str()
                    .unwrap_or("unreviewed")
            );
        }
    } else {
        println!("{}", serde_json::to_string_pretty(&value)?);
    }
    Ok(())
}

pub async fn run(command: Commands) -> Result<()> {
    match command {
        Commands::List { auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            display(api.get(PATH).await?, auth.output)
        }
        Commands::Show { slug: entry, auth } => {
            slug(&entry)?;
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            display(
                current(&mut api, &entry)
                    .await?
                    .context("Catalog entry not found")?,
                auth.output,
            )
        }
        Commands::Preview {
            slug: entry,
            kind,
            id,
            version,
            auth,
        } => {
            slug(&entry)?;
            anyhow::ensure!(
                matches!(kind.as_str(), "skill" | "skillset"),
                "Use skill or skillset"
            );
            super::admin_assistant::parse_skill(&format!("{id}@{version}"))
                .map_err(anyhow::Error::msg)?;
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("kind", &kind)
                .append_pair("id", &id)
                .append_pair("version", &version)
                .finish();
            display(
                api.get(&format!("{PATH}/{entry}/source-preview?{query}"))
                    .await?,
                auth.output,
            )
        }
        Commands::Set {
            slug: entry,
            file,
            expect_instructions_sha256,
            expect_direct_member,
            expect_member_version,
            auth,
        } => {
            slug(&entry)?;
            anyhow::ensure!(
                std::fs::metadata(&file)?.len() <= 64 * 1024,
                "Catalog file exceeds 64 KiB"
            );
            let raw = std::fs::read_to_string(&file)?;
            let mut body: Value =
                serde_saphyr::from_str(&raw).context("Invalid catalog JSON/YAML")?;
            let object = body
                .as_object_mut()
                .context("Catalog request must be an object")?;
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            if !object.contains_key("expected_revision") {
                object.insert(
                    "expected_revision".into(),
                    json!(revision(current(&mut api, &entry).await?.as_ref())?),
                );
            }
            if let Some(expected) = expect_instructions_sha256 {
                object.insert("expect_instructions_sha256".into(), json!(expected));
            }
            if !expect_direct_member.is_empty() {
                object.insert("expect_direct_members".into(), json!(expect_direct_member));
            }
            if !expect_member_version.is_empty() {
                let expected = expect_member_version
                    .into_iter()
                    .map(|value| {
                        let (id, version) = value.rsplit_once('@').expect("clap validated");
                        (id.to_owned(), version.to_owned())
                    })
                    .collect::<BTreeMap<_, _>>();
                object.insert("expect_member_versions".into(), json!(expected));
            }
            display(
                api.put(&format!("{PATH}/{entry}"), &body).await?,
                auth.output,
            )
        }
        Commands::Publish { slug: entry, auth } => {
            slug(&entry)?;
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let row = current(&mut api, &entry)
                .await?
                .context("Catalog entry not found")?;
            display(
                api.post(
                    &format!("{PATH}/{entry}/publish"),
                    &json!({"expected_revision":revision(Some(&row))?}),
                )
                .await?,
                auth.output,
            )
        }
        Commands::Retire { slug: entry, auth } => {
            slug(&entry)?;
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let row = current(&mut api, &entry)
                .await?
                .context("Catalog entry not found")?;
            display(
                api.put(
                    &format!("{PATH}/{entry}"),
                    &json!({"expected_revision":revision(Some(&row))?,"status":"retired"}),
                )
                .await?,
                auth.output,
            )
        }
        Commands::Reconcile { slug: entry, auth } => {
            if let Some(entry) = &entry {
                slug(entry)?;
            }
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            display(
                api.post(&format!("{PATH}/reconcile"), &json!({"slug":entry}))
                    .await?,
                auth.output,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::mock_auth;
    use std::io::Write;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, method, path},
    };

    #[tokio::test]
    async fn set_reads_cas_revision_and_preserves_explicit_source_review_and_expectations() {
        let server = MockServer::start().await;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let body = json!({"source":{"kind":"skillset","id":"30000000-0000-4000-8000-000000000001","version":"1.0"},"review":{"parts":["source","meta","curated"],"suitability_note":"TEST DATA ONLY."}});
        write!(file, "{body}").unwrap();
        Mock::given(method("GET"))
            .and(path(format!("/api/v1{PATH}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"items":[{"slug":"test-catalog","revision":7}]})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let mut expected = body;
        expected["expected_revision"] = json!(7);
        expected["expect_instructions_sha256"] = json!("a".repeat(64));
        expected["expect_direct_members"] = json!(["30000000-0000-4000-8000-000000000002"]);
        expected["expect_member_versions"] = json!({"30000000-0000-4000-8000-000000000002":"2.0"});
        Mock::given(method("PUT"))
            .and(path(format!("/api/v1{PATH}/test-catalog")))
            .and(body_json(expected))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"slug":"test-catalog","revision":8})),
            )
            .expect(1)
            .mount(&server)
            .await;
        run(Commands::Set {
            slug: "test-catalog".into(),
            file: file.path().into(),
            expect_instructions_sha256: Some("a".repeat(64)),
            expect_direct_member: vec!["30000000-0000-4000-8000-000000000002".into()],
            expect_member_version: vec!["30000000-0000-4000-8000-000000000002@2.0".into()],
            auth: mock_auth(server.uri()),
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn explicit_revision_conflict_is_returned_without_rebasing_or_extra_reads() {
        let server = MockServer::start().await;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        write!(file, "{{\"expected_revision\":3,\"status\":\"retired\"}}").unwrap();
        Mock::given(method("PUT"))
            .and(path(format!("/api/v1{PATH}/test-catalog")))
            .and(body_json(json!({"expected_revision":3,"status":"retired"})))
            .respond_with(ResponseTemplate::new(409).set_body_json(
                json!({"error":"conflict","error_code":1000,"message":"Catalog changed"}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        assert!(
            run(Commands::Set {
                slug: "test-catalog".into(),
                file: file.path().into(),
                expect_instructions_sha256: None,
                expect_direct_member: vec![],
                expect_member_version: vec![],
                auth: mock_auth(server.uri())
            })
            .await
            .is_err()
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn invalid_slug_and_oversized_request_never_reach_the_api() {
        let server = MockServer::start().await;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&vec![b'x'; 65537]).unwrap();
        assert!(
            run(Commands::Set {
                slug: "test-catalog".into(),
                file: file.path().into(),
                expect_instructions_sha256: None,
                expect_direct_member: vec![],
                expect_member_version: vec![],
                auth: mock_auth(server.uri())
            })
            .await
            .is_err()
        );
        assert!(
            run(Commands::Show {
                slug: "../unsafe".into(),
                auth: mock_auth(server.uri())
            })
            .await
            .is_err()
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}
