use anyhow::{Context, Result, bail};
use comfy_table::{Table, presets::UTF8_FULL_CONDENSED};
use serde_json::Value;
use tokio::io::AsyncWriteExt;

use crate::api::ApiClient;
use crate::cli::{OutputFormat, ProxyCommands};

pub async fn run(command: ProxyCommands) -> Result<()> {
    match command {
        ProxyCommands::Discover { auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let services: Value = api.get("/proxy/services").await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&services)?);
                }
                OutputFormat::Table => {
                    let items = services
                        .get("services")
                        .and_then(|v| v.as_array())
                        .or_else(|| services.as_array());
                    if let Some(items) = items {
                        if items.is_empty() {
                            eprintln!("No proxyable services found.");
                            eprintln!("Use `nyxid service add <slug>` to add a service.");
                            return Ok(());
                        }

                        let mut table = Table::new();
                        table.load_preset(UTF8_FULL_CONDENSED);
                        table.set_header(["Slug", "Name", "Status", "Proxy URL"]);

                        for svc in items {
                            let slug = svc["slug"]
                                .as_str()
                                .or(svc["service_slug"].as_str())
                                .unwrap_or("-");
                            let name = svc["name"]
                                .as_str()
                                .or(svc["label"].as_str())
                                .unwrap_or("-");
                            let status = svc["status"].as_str().unwrap_or("active");
                            let proxy_url =
                                format!("{}/api/v1/proxy/s/{slug}/", api.base_url_root());
                            table.add_row([slug, name, status, &proxy_url]);
                        }
                        eprintln!("{table}");
                    }
                }
            }
            Ok(())
        }

        ProxyCommands::Request {
            service,
            path,
            method,
            data,
            headers,
            approval_wait,
            no_approval_wait,
            stream,
            envelope,
            by_id,
            via_service,
            auth,
        } => {
            if envelope && !matches!(auth.output, OutputFormat::Json) {
                bail!("--envelope requires --output json");
            }
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            if !matches!(method.to_ascii_uppercase().as_str(), "GET" | "HEAD") {
                api = api.without_token_refresh();
            }

            // Build proxy path
            let trimmed_path = path.trim_start_matches('/');
            let mut proxy_path = if by_id {
                if trimmed_path.is_empty() {
                    format!("/proxy/{service}")
                } else {
                    format!("/proxy/{service}/{trimmed_path}")
                }
            } else if trimmed_path.is_empty() {
                format!("/proxy/s/{service}")
            } else {
                format!("/proxy/s/{service}/{trimmed_path}")
            };

            // Append ?_nyxid_via= so the server uses a specific
            // UserService instead of the auto-resolution cascade.
            if let Some(ref us_id) = via_service {
                let sep = if proxy_path.contains('?') { "&" } else { "?" };
                proxy_path.push_str(&format!("{sep}_nyxid_via={}", urlencoding::encode(us_id)));
            }

            // Parse headers
            let mut parsed_headers: Vec<(String, String)> = headers
                .iter()
                .filter_map(|h| {
                    let mut parts = h.splitn(2, ':');
                    let key = parts.next()?.trim().to_string();
                    let value = parts.next()?.trim().to_string();
                    Some((key, value))
                })
                .collect();

            if !parsed_headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("x-nyxid-approval-mode"))
            {
                parsed_headers.push(("X-NyxID-Approval-Mode".into(), "async".into()));
            }

            const WAIT_HEADER: &str = "X-NyxID-Approval-Wait-Seconds";
            let mut supplied = parsed_headers
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case(WAIT_HEADER));
            let budget = if let Some((_, value)) = supplied.next() {
                if supplied.next().is_some() || approval_wait.is_some() || no_approval_wait {
                    bail!("Specify the approval wait budget only once");
                }
                Some(
                    value
                        .parse::<u32>()
                        .ok()
                        .filter(|n| {
                            (10..=300).contains(n) && value.bytes().all(|b| b.is_ascii_digit())
                        })
                        .context(
                            "The approval wait header must be an integer between 10 and 300",
                        )?,
                )
            } else if no_approval_wait {
                None
            } else {
                let seconds = approval_wait.unwrap_or(80);
                parsed_headers.push((WAIT_HEADER.into(), seconds.to_string()));
                Some(seconds)
            };

            // Resolve request body (supports binary via @file or stdin)
            let body: Option<Vec<u8>> = match data.as_deref() {
                Some("-") => {
                    let mut buf = Vec::new();
                    std::io::Read::read_to_end(&mut std::io::stdin(), &mut buf)
                        .context("Failed to read stdin")?;
                    Some(buf)
                }
                Some(d) if d.starts_with('@') => {
                    let path = &d[1..];
                    Some(
                        std::fs::read(path)
                            .with_context(|| format!("Failed to read file: {path}"))?,
                    )
                }
                Some(d) => Some(d.as_bytes().to_vec()),
                None => None,
            };

            let request = api.proxy_request(&method, &proxy_path, &parsed_headers, body.as_deref());
            tokio::pin!(request);
            let resp = tokio::select! {
                biased;
                response = &mut request => response,
                () = tokio::time::sleep(std::time::Duration::from_secs(2)), if matches!(auth.output, OutputFormat::Table) => {
                    let wait = budget.map_or_else(
                        || "the server's configured timeout".into(),
                        |n| format!("up to {n} seconds"),
                    );
                    eprintln!(
                        "This request may need approval. The connected wait uses {wait}. Review it in web Approvals or run `nyxid approval list`."
                    );
                    request.await
                }
            }?;

            let status = resp.status();
            let execution_id = resp
                .headers()
                .get("x-nyxid-execution-id")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                if let Ok(value) = serde_json::from_str::<Value>(&body) {
                    if status == reqwest::StatusCode::FORBIDDEN
                        && value["error"] == "approval_required"
                        && value["error_code"] == 7000
                        && let Some(id) = value["request_id"].as_str().filter(|id| !id.is_empty())
                    {
                        let report = serde_json::json!({"status":"pending","request_id":id});
                        super::billing_support::print(&report, auth.output, || {
                            format!(
                                "Approval pending. Request ID: {id}\nRead the result with `nyxid approval status {id}` using the same credentials."
                            )
                        })?;
                        return Err(super::admin_tools::PendingReadiness { exit_code: 2 }.into());
                    }
                    if status == reqwest::StatusCode::CONFLICT
                        && value["error_code"] == 12800
                        && let Some(id) = value["message"]
                            .as_str()
                            .and_then(super::billing_support::pending_id)
                    {
                        return super::billing_support::pending(id, auth.output);
                    }
                }
                return Err(crate::api::ApiError::new(
                    format!("Proxy request {proxy_path}"),
                    status,
                    body,
                )
                .into());
            }
            if let Some(id) = &execution_id {
                eprintln!("Execution: {id}");
            }
            if envelope {
                let mut headers = serde_json::Map::new();
                for name in ["x-nyxid-execution-id", "x-nyxid-agent-id", "x-request-id"] {
                    if let Some(value) = resp.headers().get(name).and_then(|v| v.to_str().ok()) {
                        headers.insert(name.into(), Value::String(value.into()));
                    }
                }
                let body = resp.text().await.context("Failed to read response body")?;
                let body = serde_json::from_str::<Value>(&body).unwrap_or(Value::String(body));
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &serde_json::json!({"status":status.as_u16(),"execution_id":execution_id,"headers":headers,"body":body})
                    )?
                );
                return Ok(());
            }

            if stream {
                let mut stdout = tokio::io::stdout();
                let mut byte_stream = resp.bytes_stream();
                use futures::StreamExt;
                while let Some(chunk) = byte_stream.next().await {
                    let bytes = chunk.context("Failed to read response chunk")?;
                    let bytes: &[u8] = &bytes;
                    stdout
                        .write_all(bytes)
                        .await
                        .context("Failed to write to stdout")?;
                    stdout.flush().await.context("Failed to flush stdout")?;
                }
            } else {
                let body = resp.text().await.context("Failed to read response body")?;
                println!("{body}");
            }

            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::mock_auth;
    use wiremock::matchers::{body_string, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn req(
        uri: String,
        service: &str,
        p: &str,
        m: &str,
        data: Option<&str>,
        by_id: bool,
        via: Option<&str>,
    ) -> ProxyCommands {
        ProxyCommands::Request {
            service: service.to_string(),
            path: p.to_string(),
            method: m.to_string(),
            data: data.map(str::to_string),
            headers: vec![],
            approval_wait: None,
            no_approval_wait: false,
            stream: false,
            envelope: false,
            by_id,
            via_service: via.map(str::to_string),
            auth: mock_auth(uri),
        }
    }

    #[tokio::test]
    async fn discover_lists_services() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/proxy/services"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "services": [{"slug": "openai", "name": "OpenAI"}]
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ProxyCommands::Discover {
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("discover should succeed");
    }

    #[tokio::test]
    async fn request_slug_hits_proxy_s_path() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/proxy/s/openai/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .expect(1)
            .mount(&server)
            .await;

        run(req(
            server.uri(),
            "openai",
            "/v1/models",
            "GET",
            None,
            false,
            None,
        ))
        .await
        .expect("request should succeed");
    }

    #[tokio::test]
    async fn request_by_id_uses_proxy_id_path() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/proxy/svc-1/ping"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .expect(1)
            .mount(&server)
            .await;

        run(req(server.uri(), "svc-1", "/ping", "GET", None, true, None))
            .await
            .expect("by-id request should succeed");
    }

    #[tokio::test]
    async fn request_via_service_appends_query() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/proxy/s/openai/x"))
            .and(query_param("_nyxid_via", "us-1"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .expect(1)
            .mount(&server)
            .await;

        run(req(
            server.uri(),
            "openai",
            "/x",
            "GET",
            None,
            false,
            Some("us-1"),
        ))
        .await
        .expect("via-service request should succeed");
    }

    #[tokio::test]
    async fn request_defaults_json_body_to_json_content_type() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/proxy/s/api-notion/v1/pages"))
            .and(header("content-type", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .expect(1)
            .mount(&server)
            .await;

        run(req(
            server.uri(),
            "api-notion",
            "/v1/pages",
            "POST",
            Some(r#"{"parent":{"page_id":"p"}}"#),
            false,
            None,
        ))
        .await
        .expect("json post should succeed");
    }

    #[tokio::test]
    async fn request_forwards_post_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/proxy/s/openai/v1/chat"))
            .and(body_string("hello"))
            .and(header("content-type", "application/octet-stream"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .expect(1)
            .mount(&server)
            .await;

        run(req(
            server.uri(),
            "openai",
            "/v1/chat",
            "POST",
            Some("hello"),
            false,
            None,
        ))
        .await
        .expect("post request should succeed");
    }

    #[tokio::test]
    async fn discover_table_renders_services() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/proxy/services"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "services": [{"slug": "openai", "name": "OpenAI"}]
            })))
            .mount(&server)
            .await;

        run(ProxyCommands::Discover {
            auth: crate::test_support::mock_auth_with_output(
                server.uri(),
                crate::cli::OutputFormat::Table,
            ),
        })
        .await
        .expect("discover table should succeed");
    }

    #[tokio::test]
    async fn discover_table_empty() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/proxy/services"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "services": []
            })))
            .mount(&server)
            .await;

        run(ProxyCommands::Discover {
            auth: crate::test_support::mock_auth_with_output(
                server.uri(),
                crate::cli::OutputFormat::Table,
            ),
        })
        .await
        .expect("empty discover should succeed");
    }

    #[tokio::test]
    async fn request_error_status_returns_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/proxy/s/openai/v1/models"))
            .respond_with(ResponseTemplate::new(403).set_body_string("denied"))
            .mount(&server)
            .await;

        let error = run(req(
            server.uri(),
            "openai",
            "/v1/models",
            "GET",
            None,
            false,
            None,
        ))
        .await
        .expect_err("HTTP failures must produce a nonzero CLI exit");

        assert_eq!(
            error.to_string(),
            "Proxy request /proxy/s/openai/v1/models failed (HTTP 403 Forbidden): denied"
        );
    }

    #[tokio::test]
    async fn request_empty_path_slug() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/proxy/s/openai"))
            .respond_with(ResponseTemplate::new(200).set_body_string("root"))
            .mount(&server)
            .await;

        run(req(server.uri(), "openai", "", "GET", None, false, None))
            .await
            .expect("empty path should succeed");
    }

    #[tokio::test]
    async fn request_empty_path_by_id() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/proxy/svc-1"))
            .respond_with(ResponseTemplate::new(200).set_body_string("root"))
            .mount(&server)
            .await;

        run(req(server.uri(), "svc-1", "", "GET", None, true, None))
            .await
            .expect("empty path by-id should succeed");
    }

    #[tokio::test]
    async fn request_with_headers() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/proxy/s/openai/v1/x"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;

        run(ProxyCommands::Request {
            service: "openai".to_string(),
            path: "/v1/x".to_string(),
            method: "GET".to_string(),
            data: None,
            headers: vec!["X-Custom: value".to_string()],
            approval_wait: None,
            no_approval_wait: false,
            stream: false,
            envelope: false,
            by_id: false,
            via_service: None,
            auth: crate::test_support::mock_auth(server.uri()),
        })
        .await
        .expect("request with headers should succeed");
    }

    #[tokio::test]
    async fn request_file_body() {
        let server = MockServer::start().await;
        let tmp = std::env::temp_dir().join("nyxid_test_proxy_body.txt");
        std::fs::write(&tmp, "file-contents").unwrap();
        Mock::given(method("POST"))
            .and(path("/api/v1/proxy/s/svc/upload"))
            .and(body_string("file-contents"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;

        run(ProxyCommands::Request {
            service: "svc".to_string(),
            path: "/upload".to_string(),
            method: "POST".to_string(),
            data: Some(format!("@{}", tmp.display())),
            headers: vec![],
            approval_wait: None,
            no_approval_wait: false,
            stream: false,
            envelope: false,
            by_id: false,
            via_service: None,
            auth: crate::test_support::mock_auth(server.uri()),
        })
        .await
        .expect("file body should succeed");
        let _ = std::fs::remove_file(&tmp);
    }

    #[tokio::test]
    async fn request_preserves_colons_and_percent_encoded_utf8_paths() {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;

        let cases = [
            (
                false,
                None,
                "GET",
                "/v4/spreadsheets/book/values/A1:E2",
                "/api/v1/proxy/s/api-google-drive/v4/spreadsheets/book/values/A1:E2",
                None,
            ),
            (
                false,
                None,
                "GET",
                "/v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8!A1:Q3",
                "/api/v1/proxy/s/api-google-drive/v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8!A1:Q3",
                None,
            ),
            (
                false,
                None,
                "GET",
                "/v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B",
                "/api/v1/proxy/s/api-google-drive/v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B",
                None,
            ),
            (
                false,
                None,
                "GET",
                "/v4/spreadsheets/book/values/%27Sheet%27%21A1%3AE2",
                "/api/v1/proxy/s/api-google-drive/v4/spreadsheets/book/values/%27Sheet%27%21A1%3AE2",
                None,
            ),
            (
                false,
                None,
                "POST",
                "/v4/spreadsheets/book/values/Sheet1!A1:append?valueInputOption=RAW",
                "/api/v1/proxy/s/api-google-drive/v4/spreadsheets/book/values/Sheet1!A1:append",
                Some("valueInputOption=RAW"),
            ),
            (
                false,
                None,
                "GET",
                "/v4/spreadsheets/book/values/费用!A1:E2",
                "/api/v1/proxy/s/api-google-drive/v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8!A1:E2",
                None,
            ),
            (
                true,
                Some("us-123"),
                "POST",
                "/v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B:append?valueInputOption=RAW",
                "/api/v1/proxy/svc-drive/v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B:append",
                Some("valueInputOption=RAW&_nyxid_via=us-123"),
            ),
        ];

        for (by_id, via, http_method, input_path, expected_path, expected_query) in cases {
            let service = if by_id {
                "svc-drive"
            } else {
                "api-google-drive"
            };
            run(req(
                server.uri(),
                service,
                input_path,
                http_method,
                (http_method == "POST").then_some(r#"{"values":[["row"]]}"#),
                by_id,
                via,
            ))
            .await
            .unwrap_or_else(|err| panic!("CLI proxy request failed for {input_path}: {err}"));

            let requests = server.received_requests().await.unwrap();
            let last = requests.last().unwrap();
            assert_eq!(last.url.path(), expected_path, "input={input_path}");
            assert_eq!(last.url.query(), expected_query, "input={input_path}");
        }
    }
}
