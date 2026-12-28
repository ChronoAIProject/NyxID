//! Only a published, compiled GitHub job log can consume a signed Location.
//! Neither a provider error nor a redirect body is ever a tool result.
use std::{sync::LazyLock, time::Duration};

use crate::services::{
    catalog_spec_registry::{self, GITHUB_JOB_LOG},
    lark_attachment_tool::Projection,
    mcp_service::{AppError, AppResult, McpToolEndpoint, ToolResponse},
    proxy_destination,
};
use serde_json::{Value, json};
use tokio::{
    sync::{Semaphore, SemaphorePermit},
    time::{Instant, timeout_at},
};
use url::Url;

const MAX_BYTES: usize = 16 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(20);
const OUTPUT: usize = crate::services::assistant_tool_result_service::BUDGET - 1600;
const DEFAULT_LINES: usize = 100;
const MAX_LINES: usize = 500;
const SNAPSHOT: &str = "Job log snapshot. If this job is still running, the log is incomplete.";

// All connections share this process budget. Only the active permits
// allow a response buffer, and the waiters hold no downloaded log bytes.
static DOWNLOADS: Downloads = Downloads::new(6, 6);

struct Downloads {
    active: Semaphore,
    waiting: Semaphore,
}

impl Downloads {
    const fn new(active: usize, waiting: usize) -> Self {
        Self {
            active: Semaphore::const_new(active),
            waiting: Semaphore::const_new(waiting),
        }
    }

    async fn acquire(&self, until: Instant) -> Result<SemaphorePermit<'_>, Failure> {
        if let Ok(slot) = self.active.try_acquire() {
            return Ok(slot);
        }
        let _waiting = self.waiting.try_acquire().map_err(|_| Failure::Busy)?;
        timeout_at(until, self.active.acquire())
            .await
            .map_err(|_| Failure::Busy)?
            .map_err(|_| Failure::Busy)
    }
}

pub(crate) fn label_status(text: &mut String, status: &str) {
    let label = match status {
        "in_progress" => "This job is still running. Its log is incomplete.",
        "completed" => "Job log",
        "queued" | "waiting" | "pending" | "requested" => {
            "This job is waiting. Its log is incomplete."
        }
        _ => return,
    };
    if text.starts_with(SNAPSHOT) {
        text.replace_range(..SNAPSHOT.len(), label);
    }
}

pub(crate) fn candidate(endpoint: &McpToolEndpoint) -> bool {
    endpoint.method == "GET"
        && endpoint.path == GITHUB_JOB_LOG
        && endpoint.name == "get_workflow_job_log"
}

pub(crate) fn stored(
    catalog: &crate::models::downstream_service::DownstreamService,
    endpoint: &McpToolEndpoint,
) -> bool {
    static EXPECTED: LazyLock<Option<crate::services::openapi_parser::ParsedEndpoint>> =
        LazyLock::new(|| {
            let spec = catalog_spec_registry::spec_for_key("github")?;
            crate::services::openapi_parser::parse_hosted_openapi_spec_value(&spec)
                .ok()?
                .into_iter()
                .find(|op| {
                    op.method == "GET"
                        && op.path == GITHUB_JOB_LOG
                        && op.name == "get_workflow_job_log"
                })
        });
    candidate(endpoint)
        && catalog.created_by == "system"
        && !catalog.tools_manager_created
        && catalog_spec_registry::spec_key_for_slug(&catalog.slug) == Some("github")
        && api_origin(&catalog.base_url)
        && EXPECTED.as_ref().is_some_and(|expected| {
            endpoint.name == expected.name
                && endpoint.parameters == expected.parameters
                && endpoint.response == expected.response
                && endpoint.request_body_schema.is_none()
                && !endpoint.request_body_required
                && endpoint.request_content_type.is_none()
                && endpoint.target_id.is_none()
                && endpoint.async_operation.is_none()
        })
}

pub(crate) fn enabled(endpoint: &McpToolEndpoint) -> bool {
    matches!(endpoint.attachment_input, Some(Projection::GithubJobLog))
}

pub(crate) fn schema(schema: &mut Value) {
    schema["properties"]["tail_lines"] = json!({"type":"integer","minimum":1,"maximum":MAX_LINES,"default":DEFAULT_LINES,"description":"Maximum lines from the end of the log or matching excerpts."});
    schema["properties"]["contains"] = json!({"type":"string","maxLength":256,"description":"Find this exact text anywhere in the log with two surrounding lines on each side."});
}

pub(crate) fn refused() -> AppError {
    AppError::BadRequest("GitHub job log unavailable at catalog verification.".into())
}

// Only the unit-test executable can designate a pair of local mock servers.
#[cfg(test)]
tokio::task_local! {
    pub(crate) static MOCK_ORIGINS:(String,String);
}

pub(crate) fn api_origin(base: &str) -> bool {
    #[cfg(test)]
    if MOCK_ORIGINS
        .try_with(|(api, _)| api == base.trim_end_matches('/'))
        .unwrap_or(false)
    {
        return true;
    }
    base.trim_end_matches('/') == "https://api.github.com"
}

pub(crate) struct Options {
    lines: usize,
    contains: Option<String>,
}

impl Options {
    pub(crate) fn take(args: &mut Value) -> AppResult<Self> {
        let args = args.as_object_mut().ok_or_else(refused)?;
        let lines = match args.remove("tail_lines") {
            Some(v) => v
                .as_u64()
                .filter(|n| (1..=MAX_LINES as u64).contains(n))
                .ok_or_else(|| {
                    AppError::BadRequest(format!("tail_lines must be between 1 and {MAX_LINES}."))
                })? as usize,
            None => DEFAULT_LINES,
        };
        let contains = match args.remove("contains") {
            Some(Value::String(s))
                if !s.is_empty() && s.chars().count() <= 256 && !s.contains(['\r', '\n']) =>
            {
                Some(s)
            }
            None => None,
            _ => {
                return Err(AppError::BadRequest(
                    "contains must be 1 to 256 characters on one line.".into(),
                ));
            }
        };
        Ok(Self { lines, contains })
    }

    pub(crate) async fn response(
        &self,
        status: u16,
        location: Option<&str>,
        limit: Option<usize>,
    ) -> ToolResponse {
        self.read(status, location, limit, DEADLINE, &DOWNLOADS)
            .await
    }

    async fn read(
        &self,
        status: u16,
        location: Option<&str>,
        limit: Option<usize>,
        deadline: Duration,
        downloads: &Downloads,
    ) -> ToolResponse {
        let result = match (status, location) {
            (302, Some(url)) => {
                self.download_log(url, limit, Instant::now() + deadline, downloads)
                    .await
            }
            (404, _) => Err(Failure::NotFound),
            (410, _) => Err(Failure::Expired),
            (202 | 409, _) => Err(Failure::Unavailable),
            (401 | 403, _) => Err(Failure::Access),
            _ => Err(Failure::Location),
        };
        match result {
            Ok(text) => ToolResponse::execution_receipt(200, text),
            Err(failure) => failure.response(status),
        }
    }

    async fn download_log(
        &self,
        url: &str,
        limit: Option<usize>,
        until: Instant,
        downloads: &Downloads,
    ) -> Result<String, Failure> {
        // The queue and request share one deadline. Hold capacity through
        // formatting, including the transient allocation for malformed UTF-8.
        let _slot = downloads.acquire(until).await?;
        let mut bytes = timeout_at(until, download(url))
            .await
            .map_err(|_| Failure::Timeout)??;
        let size = bytes.len();
        strip_ansi(&mut bytes);
        let content = String::from_utf8_lossy(&bytes);
        if content.contains(url)
            || url
                .split_once('?')
                .is_some_and(|(_, query)| !query.is_empty() && content.contains(query))
        {
            return Err(Failure::Content);
        }
        Ok(self.render(&content, size, limit.unwrap_or(OUTPUT).min(OUTPUT)))
    }

    fn render(&self, content: &str, size: usize, budget: usize) -> String {
        use std::collections::VecDeque;
        static TIMESTAMP: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(
                r"^\x{feff}?[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?Z ?",
            )
            .unwrap()
        });
        let mut recent = VecDeque::new();
        let mut selected = VecDeque::new();
        let mut count = 0;
        let mut through = 0;
        let mut matches = 0;
        let mut last_match = None;
        let mut kept = 0;
        for line in content.lines() {
            count += 1;
            let line = TIMESTAMP.find(line).map_or(line, |m| &line[m.end()..]);
            if let Some(needle) = &self.contains {
                if let Some(offset) = line.find(needle) {
                    last_match = Some((line, offset, needle));
                    matches += 1;
                    through = count + 2;
                    selected.append(&mut recent);
                } else if count > through {
                    if recent.len() == 2 {
                        recent.pop_front();
                    }
                    recent.push_back((count, line));
                    continue;
                }
            }
            selected.push_back((count, line));
            while selected.len() > self.lines {
                selected.pop_front();
            }
        }
        // Work backwards so the final error survives even a very long line.
        // Count JSON escaping against the chat budget as well as UTF-8 bytes.
        let mut room = budget.saturating_sub(240);
        let mut parts = Vec::new();
        let mut next = None;
        let mut clipped = false;
        for (number, line) in selected.into_iter().rev() {
            if room < 8 {
                break;
            }
            if next.is_some_and(|n| n != number + 1) {
                parts.push("…");
                room -= 5;
            }
            room -= 2;
            let mut start = line.len();
            for (index, ch) in line.char_indices().rev() {
                let cost = match ch {
                    '"' | '\\' | '\r' | '\t' => 2,
                    _ => ch.len_utf8(),
                };
                if cost > room {
                    clipped = true;
                    break;
                }
                room -= cost;
                start = index;
            }
            kept += 1;
            parts.push(&line[start..]);
            next = Some(number);
            if clipped {
                break;
            }
        }
        // A tiny tail or a very long context line could otherwise push
        // every match out of the result. Keep a bounded excerpt of the last hit.
        if let Some((line, offset, needle)) = last_match
            && !parts.iter().any(|part| part.contains(needle.as_str()))
        {
            let start = line.ceil_char_boundary(offset.saturating_sub(128));
            let end = line.floor_char_boundary((offset + needle.len() + 128).min(line.len()));
            parts.clear();
            parts.push(&line[start..end]);
            clipped = true;
        }
        let omitted = clipped || kept < count;
        let mut header = format!("{SNAPSHOT} ({size} bytes, {count} lines");
        if self.contains.is_some() {
            header.push_str(&format!(", {matches} matching lines"));
        }
        if omitted {
            header.push_str(", content omitted");
        }
        header.push_str(")\n");
        parts.reverse();
        header.push_str(&parts.join("\n"));
        header.truncate(header.floor_char_boundary(budget));
        header
    }
}

// Compact the downloaded buffer in place. Each match is found in the
// untouched suffix, and every retained byte moves at most once.
fn strip_ansi(bytes: &mut Vec<u8>) {
    static ANSI: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
        regex::bytes::Regex::new(
            r"(?:\x1b\[|\x{9b})[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b\r\n]*(?:\x07|\x1b\\)|[\x00-\x08\x0b-\x0c\x0e-\x1f\x7f-\x9f]",
        ).unwrap()
    });
    let mut read = 0;
    let mut write = 0;
    while let Some(found) = ANSI.find_at(bytes, read) {
        let range = found.range();
        if write != read {
            bytes.copy_within(read..range.start, write);
        }
        write += range.start - read;
        read = range.end;
    }
    if write != read {
        bytes.copy_within(read.., write);
        bytes.truncate(write + bytes.len() - read);
    }
}

enum Failure {
    Busy,
    Location,
    Access,
    NotFound,
    Expired,
    Unavailable,
    Download,
    TooLarge,
    Timeout,
    Content,
}

impl Failure {
    fn response(self, first_status: u16) -> ToolResponse {
        let (status, message) = match self {
            Self::Busy => (
                503,
                "GitHub job log downloads are busy. Please try again in a moment.",
            ),
            Self::Location => (502, "GitHub job log unavailable at location verification."),
            Self::Access => (
                first_status,
                "GitHub refused job log access. Check repo or Actions read permission.",
            ),
            Self::Unavailable => (
                409,
                "No job log is available yet. Check get_workflow_job for the current status.",
            ),
            Self::NotFound => (
                404,
                "GitHub could not find this job or log. Check the repository, job ID and Actions read access.",
            ),
            Self::Expired => (
                410,
                "GitHub no longer has this log. It expired or was removed.",
            ),
            Self::Download => (502, "GitHub job log unavailable at download."),
            Self::Timeout => (504, "GitHub job log download timed out."),
            Self::TooLarge => (413, "GitHub job log exceeds the 16 MiB download limit."),
            Self::Content => (502, "GitHub job log unavailable at content verification."),
        };
        let mut result = ToolResponse::execution_receipt(status, message.into());
        if status != first_status {
            result.raw_downstream_status = Some(first_status);
            result.receipt_body_error_code = Some(if matches!(self, Self::TooLarge) {
                "response_body_too_large"
            } else {
                "response_validation_failed"
            });
        }
        result
    }
}

fn allowed(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    // GitHub's REST example uses Pipelines. Hosted runners also use the
    // results receiver and GitHub Actions production result storage accounts.
    let storage = host
        .strip_prefix("productionresultssa")
        .and_then(|s| s.strip_suffix(".blob.core.windows.net"))
        .is_some_and(|account| !account.is_empty() && account.bytes().all(|b| b.is_ascii_digit()));
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && (matches!(
            host,
            "pipelines.actions.githubusercontent.com"
                | "results-receiver.actions.githubusercontent.com"
        ) || storage)
}

async fn download(raw: &str) -> Result<Vec<u8>, Failure> {
    if raw.len() > crate::services::channel_media_service::MAX_MEDIA_URL_BYTES {
        return Err(Failure::Location);
    }
    let url = Url::parse(raw).map_err(|_| Failure::Location)?;
    if !allowed(&url) {
        return Err(Failure::Location);
    }
    // The public-only connector passes precisely the validated DNS answers
    // to reqwest. No proxy, default headers, cookies, redirects or retries.
    let client = proxy_destination::http::for_url(None, "", &url, true)
        .map_err(|_| Failure::Location)?
        .single_attempt()
        .map_err(|_| Failure::Download)?;
    #[cfg(test)]
    let url = MOCK_ORIGINS
        .try_with(|(_, storage)| {
            let mut local = Url::parse(storage).unwrap();
            local.set_path(url.path());
            local.set_query(url.query());
            local
        })
        .unwrap_or(url);
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|_| Failure::Download)?;
    match response.status().as_u16() {
        200 => (),
        404 => return Err(Failure::NotFound),
        410 => return Err(Failure::Expired),
        _ => return Err(Failure::Download),
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_BYTES as u64)
    {
        return Err(Failure::TooLarge);
    }
    let mut bytes = Vec::with_capacity(response.content_length().unwrap_or_default() as usize);
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Download)? {
        if bytes.len() + chunk.len() > MAX_BYTES {
            return Err(Failure::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

    const URL: &str = "https://pipelines.actions.githubusercontent.com/log?sig=private-marker";

    fn options(mut args: Value) -> Options {
        Options::take(&mut args).unwrap()
    }

    #[test]
    fn github_job_log_only_the_compiled_catalog_contract_enables_the_reader() {
        let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
        catalog.created_by = "system".into();
        catalog.slug = "api-github".into();
        catalog.base_url = "https://api.github.com".into();
        let spec = catalog_spec_registry::spec_for_slug(&catalog.slug).unwrap();
        let parsed =
            crate::services::openapi_parser::parse_hosted_openapi_spec_value(&spec).unwrap();
        let mut endpoint = crate::services::mcp_service::parsed_endpoints_to_mcp(parsed)
            .endpoints
            .into_iter()
            .find(candidate)
            .unwrap();
        assert!(!enabled(&endpoint));
        assert!(stored(&catalog, &endpoint));
        catalog.base_url = "https://api.github.com.example.org".into();
        assert!(!stored(&catalog, &endpoint));
        catalog.base_url = "https://api.github.com".into();
        catalog.created_by = "another".into();
        assert!(!stored(&catalog, &endpoint));
        catalog.created_by = "system".into();
        endpoint.parameters = None;
        assert!(!stored(&catalog, &endpoint));
        for mut invalid in [
            json!({"contains":""}),
            json!({"contains":["x"]}),
            json!({"tail_lines":0}),
            json!({"tail_lines":501}),
        ] {
            assert!(Options::take(&mut invalid).is_err());
        }
    }

    #[test]
    fn github_job_log_big_tail_literal_context_and_wire_budget() {
        let content = format!(
            "{}\nbefore 2\nbefore 1\n2026-01-02T15:41:20.1234567Z \x1b[31merror [0]\x1b[0m\nafter 1\nafter 2\n{}done\n",
            "earlier\n".repeat(10000),
            "later\n".repeat(10000)
        );
        let size = content.len();
        let mut bytes = content.into_bytes();
        let allocation = bytes.as_ptr();
        strip_ansi(&mut bytes);
        assert_eq!(bytes.as_ptr(), allocation);
        let content = String::from_utf8(bytes).unwrap();
        let tail = options(json!({})).render(&content, size, OUTPUT);
        assert!(
            tail.contains(&format!("{size} bytes"))
                && tail.contains("omitted")
                && tail.ends_with("done")
        );
        assert!(!tail.contains("error"));
        let excerpt = options(json!({"contains":"[0]"})).render(&content, content.len(), OUTPUT);
        assert!(
            excerpt.ends_with("before 2\nbefore 1\nerror [0]\nafter 1\nafter 2"),
            "{excerpt}"
        );
        assert!(excerpt.contains("1 matching lines"));
        let one = options(json!({"contains":"[0]", "tail_lines":1}));
        assert!(
            one.render(&content, content.len(), OUTPUT)
                .ends_with("error [0]")
        );
        let wide = format!("error [0]{}", "😀".repeat(100_000));
        assert!(one.render(&wide, wide.len(), OUTPUT).contains("error [0]"));
        assert!(
            options(json!({"contains":"absent"}))
                .render(&content, content.len(), OUTPUT)
                .contains("0 matching lines")
        );
        let long = format!("{}last", "\"\\😀\t".repeat(50_000));
        let text = options(json!({})).render(&long, long.len(), OUTPUT);
        assert!(text.ends_with("last") && text.contains("omitted"));
        assert!(
            crate::services::assistant_tool_result_service::envelope(&text)
                .to_string()
                .len()
                < crate::services::assistant_tool_result_service::BUDGET
        );
    }

    #[tokio::test]
    async fn github_job_log_rejects_unsafe_locations_private_dns_and_non_302() {
        for bad in [
            "http://pipelines.actions.githubusercontent.com/log",
            "https://untrusted.blob.core.windows.net/log",
            "https://productionresultssafoo.blob.core.windows.net/log",
            "https://productionresultssa.blob.core.windows.net/log",
            "https://pipelines.actions.githubusercontent.com.example.org/log",
            "https://example.org@pipelines.actions.githubusercontent.com/log",
            "https://pipelines.actions.githubusercontent.com:444/log",
            "https://127.0.0.1/log",
            "https://[::1]/log",
        ] {
            assert!(!allowed(&Url::parse(bad).unwrap()));
        }
        assert!(allowed(
            &Url::parse("https://productionresultssa1.blob.core.windows.net/log").unwrap()
        ));
        let opts = options(json!({}));
        let private = crate::services::channel_media_service::TestPinnedTransport {
            target: URL.into(),
            host: "pipelines.actions.githubusercontent.com".into(),
            addresses: vec!["10.0.0.1:443".parse().unwrap()],
            builder: std::sync::Arc::new(|| reqwest::Client::builder().no_proxy()),
        };
        let result = crate::services::channel_media_service::TEST_PINNED_TRANSPORT
            .scope(private, opts.response(302, Some(URL), None))
            .await;
        assert_eq!(result.status, 502);
        assert!(!format!("{result:?}").contains("private-marker"));
        for (status, reason) in [
            (301, "verification"),
            (307, "verification"),
            (404, "could not find this job"),
            (410, "GitHub no longer has this log"),
            (409, "available yet"),
            (202, "available yet"),
            (403, "Actions read"),
        ] {
            let result = opts.response(status, Some(URL), None).await;
            assert!(result.text.contains(reason) && !result.text.contains("private-marker"));
        }
    }

    #[tokio::test]
    async fn github_job_log_queue_is_bounded_and_shares_the_download_deadline() {
        let pool = Downloads::new(1, 1);
        let slot = pool.active.try_acquire().unwrap();
        let server = MockServer::start().await;
        Mock::given(path("/log"))
            .respond_with(ResponseTemplate::new(200).set_body_string("done"))
            .mount(&server)
            .await;
        MOCK_ORIGINS
            .scope((String::new(), server.uri()), async {
                let opts = options(json!({}));
                let waiting = opts.read(302, Some(URL), None, DEADLINE, &pool);
                tokio::pin!(waiting);
                assert!(futures::poll!(&mut waiting).is_pending());
                assert_eq!(pool.waiting.available_permits(), 0);
                let busy = opts.read(302, Some(URL), None, DEADLINE, &pool).await;
                assert_eq!(busy.status, 503);
                assert!(busy.text.contains("try again in a moment"));
                assert!(!format!("{busy:?}").contains("private-marker"));
                assert!(server.received_requests().await.unwrap().is_empty());
                drop(slot);
                let result = waiting.await;
                assert_eq!(result.status, 200);
                assert!(result.text.ends_with("done"));
                assert_eq!(pool.active.available_permits(), 1);
                let _hold = pool.active.try_acquire().unwrap();
                let expired = opts
                    .read(302, Some(URL), None, Duration::from_millis(10), &pool)
                    .await;
                assert_eq!(expired.status, 503);
                assert_eq!(pool.waiting.available_permits(), 1);
                assert_eq!(server.received_requests().await.unwrap().len(), 1);
            })
            .await;
    }

    #[tokio::test]
    async fn github_job_log_download_rejects_second_redirect_large_echo_expiry_and_timeout() {
        let server = MockServer::start().await;
        for (name, template) in [
            (
                "redirect",
                ResponseTemplate::new(302)
                    .insert_header("location", format!("{}/forbidden", server.uri())),
            ),
            (
                "oversized",
                ResponseTemplate::new(200).set_body_bytes(vec![b'a'; MAX_BYTES + 1]),
            ),
            (
                "echo",
                ResponseTemplate::new(200).set_body_string("sig=private-marker"),
            ),
            ("gone", ResponseTemplate::new(410).set_body_string(URL)),
            (
                "slow",
                ResponseTemplate::new(200).set_delay(Duration::from_secs(2)),
            ),
        ] {
            Mock::given(path(format!("/{name}")))
                .respond_with(template)
                .mount(&server)
                .await;
        }
        let opts = options(json!({}));
        MOCK_ORIGINS
            .scope((String::new(), server.uri()), async {
                for (name, status) in [
                    ("redirect", 502),
                    ("oversized", 413),
                    ("echo", 502),
                    ("gone", 410),
                    ("slow", 504),
                ] {
                    let location = URL.replace("/log?", &format!("/{name}?"));
                    let deadline = if name == "slow" {
                        Duration::from_millis(100)
                    } else {
                        DEADLINE
                    };
                    let result = opts
                        .read(302, Some(&location), None, deadline, &DOWNLOADS)
                        .await;
                    assert_eq!(result.status, status, "{name}");
                    assert_eq!(result.wire_downstream_status(), Some(302));
                    assert!(!format!("{result:?}").contains("private-marker"));
                }
            })
            .await;
        assert!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|r| r.url.path() != "/forbidden")
        );
    }
}
