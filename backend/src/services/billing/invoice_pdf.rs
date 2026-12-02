//! Owner-checked Lago PDF delivery with a numeric SGD addendum.
use crate::{
    config::AppConfig,
    errors::{AppError, AppResult},
    models::billing_fx::BillingInvoiceFxSnapshot,
};
use lopdf::{
    Document, IncrementalDocument, Object, Stream,
    content::{Content, Operation},
    dictionary,
};
use url::Url;
const MAX_BYTES: usize = 10 * 1024 * 1024;
fn unavailable() -> AppError {
    AppError::InvoicePdfUnavailable
}
/// Convert only provider/validation errors; database and other infrastructure
/// errors retain their own identity and never acquire a manual-fallback contract.
pub(crate) fn provider_error(error: AppError) -> AppError {
    match error {
        AppError::BillingProviderUnavailable(_) | AppError::ValidationError(_) => unavailable(),
        other => other,
    }
}
pub fn allowed_url(raw: &str, c: &AppConfig) -> AppResult<Url> {
    let url = Url::parse(raw).map_err(|_| unavailable())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(unavailable());
    }
    let origins = c
        .lago_api_url
        .iter()
        .chain(c.lago_file_origin_allowlist.iter());
    if !origins
        .filter_map(|v| Url::parse(v).ok())
        .any(|o| o.origin() == url.origin())
    {
        return Err(unavailable());
    }
    Ok(url)
}
fn fetch_refusal(code: &'static str, hop: usize) -> AppError {
    tracing::warn!(code, hop, "Invoice PDF retrieval unavailable");
    unavailable()
}
pub async fn fetch(raw: &str, c: &AppConfig) -> AppResult<Vec<u8>> {
    let operation = async {
        let mut url = allowed_url(raw, c).map_err(|_| fetch_refusal("origin_not_allowed", 0))?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| fetch_refusal("client_unavailable", 0))?;
        for hop in 0..=3 {
            // Dedicated unauthenticated client: no caller/provider credentials or cookies.
            let mut response = client
                .get(url.clone())
                .send()
                .await
                .map_err(|_| fetch_refusal("transport", hop))?;
            if response.status().is_redirection() {
                if hop == 3 {
                    return Err(fetch_refusal("too_many_redirects", hop));
                }
                if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                    return Err(fetch_refusal("redirect_status", hop));
                }
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| fetch_refusal("invalid_location", hop))?;
                let next = url
                    .join(location)
                    .map_err(|_| fetch_refusal("invalid_location", hop))?;
                url = allowed_url(next.as_str(), c)
                    .map_err(|_| fetch_refusal("origin_not_allowed", hop + 1))?;
                // Drop the body without reading it (zero redirect body bytes retained).
                // Signed URLs, Locations and query strings are never logged.
                continue;
            }
            if !response.status().is_success() {
                return Err(fetch_refusal("http_status", hop));
            }
            if response
                .content_length()
                .is_some_and(|n| n > MAX_BYTES as u64)
            {
                return Err(fetch_refusal("too_large", hop));
            }
            let mut bytes = vec![];
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| fetch_refusal("transport", hop))?
            {
                if bytes
                    .len()
                    .checked_add(chunk.len())
                    .is_none_or(|n| n > MAX_BYTES)
                {
                    return Err(fetch_refusal("too_large", hop));
                }
                bytes.extend_from_slice(&chunk);
            }
            if !bytes.starts_with(b"%PDF-") {
                return Err(fetch_refusal("not_pdf", hop));
            }
            return Ok(bytes);
        }
        Err(fetch_refusal("too_many_redirects", 3))
    };
    tokio::time::timeout(std::time::Duration::from_secs(15), operation)
        .await
        .map_err(|_| fetch_refusal("timeout", 0))?
}

// Three explicit objects plus the writer's xref stream and its trailer Size.
// All arithmetic in lopdf's unchecked allocator/writer is covered before use.
fn allocation_high_water(original: &Document) -> AppResult<u32> {
    let high = original
        .objects
        .keys()
        .map(|id| id.0)
        .max()
        .unwrap_or(0)
        .max(original.max_id);
    high.checked_add(5).ok_or_else(unavailable)?;
    Ok(high)
}

fn ascii(value: &str) -> String {
    value
        .chars()
        .take(200)
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '?'
            }
        })
        .collect()
}
fn money(cents: i64) -> String {
    let v = i128::from(cents);
    format!(
        "{}{}.{:02}",
        if v < 0 { "-" } else { "" },
        v.abs() / 100,
        v.abs() % 100
    )
}
pub fn append(bytes: Vec<u8>, snapshot: &BillingInvoiceFxSnapshot) -> AppResult<Vec<u8>> {
    if bytes.len() > MAX_BYTES || !bytes.starts_with(b"%PDF-") {
        return Err(unavailable());
    }
    let original = Document::load_mem(&bytes).map_err(|_| unavailable())?;
    if original.is_encrypted()
        || original.objects.len() > 100_000
        || original.get_pages().len() > 1000
    {
        return Err(unavailable());
    }
    let root = original
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .map_err(|_| unavailable())?;
    let pages = original
        .get_object(root)
        .and_then(Object::as_dict)
        .and_then(|d| d.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(|_| unavailable())?;
    let high_water = allocation_high_water(&original)?;
    let mut update = IncrementalDocument::create_from(bytes, original);
    update.new_document.max_id = high_water;
    update
        .opt_clone_object_to_new_document(pages)
        .map_err(|_| unavailable())?;
    let s = &snapshot.current.sgd;
    let usd = &snapshot.current.usd;
    let lines = vec![
        "SGD Equivalent Summary".to_owned(),
        format!("Invoice: {}", ascii(&snapshot.invoice_number)),
        format!("Issuing date: {}", ascii(&snapshot.issuing_date)),
        format!("USD to SGD: {}", ascii(&s.fx_rate)),
        format!("Rate effective date: {}", ascii(&s.fx_effective_date)),
        format!("Rate source: {}", ascii(&s.fx_source)),
        format!("Rate ID: {}", ascii(&s.fx_rate_id)),
        "Rounding: half up to SGD cents per line".into(),
        format!(
            "Subtotal excluding GST: USD {} | SGD {}",
            usd.subtotal,
            money(s.subtotal_cents)
        ),
        format!("GST: USD {} | SGD {}", usd.tax_total, money(s.tax_cents)),
        format!(
            "Rounding adjustment: SGD {}",
            money(s.rounding_adjustment_cents)
        ),
        format!(
            "Total including GST: USD {} | SGD {}",
            usd.total,
            money(s.total_cents)
        ),
        format!(
            "Prepaid credits applied: USD {} | SGD {}",
            usd.prepaid_credits_applied,
            money(s.prepaid_credits_applied_cents)
        ),
        format!(
            "Amount due: USD {} | SGD {}",
            usd.amount_due,
            money(s.amount_due_cents)
        ),
        "The original invoice pages precede this summary.".into(),
    ];
    let mut ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 11.into()]),
        Operation::new("Td", vec![45.into(), 790.into()]),
        Operation::new("TL", vec![22.into()]),
    ];
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            ops.push(Operation::new("T*", vec![]));
        }
        ops.push(Operation::new(
            "Tj",
            vec![Object::string_literal(line.as_bytes())],
        ));
    }
    ops.push(Operation::new("ET", vec![]));
    let doc = &mut update.new_document;
    let font =
        doc.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"});
    let content = doc.add_object(Stream::new(
        dictionary! {},
        Content { operations: ops }
            .encode()
            .map_err(|_| unavailable())?,
    ));
    let page=doc.add_object(dictionary!{"Type"=>"Page","Parent"=>pages,"MediaBox"=>vec![0.into(),0.into(),595.into(),842.into()],"Resources"=>dictionary!{"Font"=>dictionary!{"F1"=>font}},"Contents"=>content});
    let tree = doc
        .get_object_mut(pages)
        .and_then(Object::as_dict_mut)
        .map_err(|_| unavailable())?;
    let count = tree
        .get(b"Count")
        .and_then(Object::as_i64)
        .map_err(|_| unavailable())?
        .checked_add(1)
        .ok_or_else(unavailable)?;
    tree.get_mut(b"Kids")
        .and_then(Object::as_array_mut)
        .map_err(|_| unavailable())?
        .push(page.into());
    tree.set("Count", count);
    let mut out = vec![];
    update.save_to(&mut out).map_err(|_| unavailable())?;
    Ok(out)
}

// Parsing occurs in a re-executed child with the same resource ceilings as
// document extraction; malformed provider PDFs cannot exhaust server workers.
static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
#[derive(serde::Serialize, serde::Deserialize)]
struct WorkerInput {
    bytes: Vec<u8>,
    snapshot: BillingInvoiceFxSnapshot,
}
pub(crate) fn worker() {
    use std::io::{Read, Write};
    let mut input = Vec::new();
    if std::io::stdin()
        .take((MAX_BYTES * 5 + 1) as u64)
        .read_to_end(&mut input)
        .is_err()
        || input.len() > MAX_BYTES * 5
    {
        std::process::exit(1);
    }
    let input: WorkerInput = match serde_json::from_slice(&input) {
        Ok(v) => v,
        Err(_) => std::process::exit(1),
    };
    match append(input.bytes, &input.snapshot) {
        Ok(bytes) => {
            let mut stdout = std::io::stdout().lock();
            if stdout
                .write_all(b"NYX_INVOICE_PDF\n")
                .and_then(|_| stdout.write_all(&bytes))
                .is_err()
            {
                std::process::exit(1);
            }
        }
        Err(_) => std::process::exit(1),
    }
}
pub async fn render(bytes: Vec<u8>, snapshot: BillingInvoiceFxSnapshot) -> AppResult<Vec<u8>> {
    use std::process::Stdio;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let operation = async {
        let _permit = WORKERS.acquire().await.map_err(|_| unavailable())?;
        let executable = std::env::current_exe().map_err(|_| unavailable())?;
        let mut command = tokio::process::Command::new(&executable);
        #[cfg(not(test))]
        command.arg("--invoice-pdf-worker");
        #[cfg(test)]
        command.args([
            "--ignored",
            "--exact",
            "services::billing::invoice_pdf::tests::invoice_pdf_worker",
            "--nocapture",
        ]);
        command
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        command.env("MALLOC_ARENA_MAX", "1");
        #[cfg(target_os = "linux")]
        let address_space = 1024_u64 * 1024 * 1024;
        #[cfg(all(test, target_os = "linux"))]
        let address_space =
            address_space.saturating_add(executable.metadata().map_err(|_| unavailable())?.len());
        #[cfg(unix)]
        unsafe {
            command.pre_exec(move || {
                let cpu = libc::rlimit {
                    rlim_cur: 6,
                    rlim_max: 6,
                };
                if libc::setrlimit(libc::RLIMIT_CPU, &cpu) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                #[cfg(target_os = "linux")]
                {
                    let memory = libc::rlimit {
                        rlim_cur: address_space,
                        rlim_max: address_space,
                    };
                    if libc::setrlimit(libc::RLIMIT_AS, &memory) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let mut child = command.spawn().map_err(|_| unavailable())?;
        let mut stdin = child.stdin.take().ok_or_else(unavailable)?;
        let stdout = child.stdout.take().ok_or_else(unavailable)?;
        let input =
            serde_json::to_vec(&WorkerInput { bytes, snapshot }).map_err(|_| unavailable())?;
        let send = async move {
            stdin.write_all(&input).await?;
            stdin.shutdown().await?;
            drop(stdin);
            Ok::<_, std::io::Error>(())
        };
        let receive = async move {
            let mut output = vec![];
            stdout
                .take((MAX_BYTES + 128 * 1024) as u64)
                .read_to_end(&mut output)
                .await?;
            Ok::<_, std::io::Error>(output)
        };
        let (_, output) = tokio::try_join!(send, receive).map_err(|_| unavailable())?;
        if !child.wait().await.map_err(|_| unavailable())?.success() {
            return Err(unavailable());
        }
        let marker = b"NYX_INVOICE_PDF\n";
        let start = output
            .windows(marker.len())
            .position(|w| w == marker)
            .ok_or_else(unavailable)?
            + marker.len();
        let pdf = output[start..].to_vec();
        if pdf.len() > MAX_BYTES + 64 * 1024 || !pdf.starts_with(b"%PDF-") {
            return Err(unavailable());
        }
        Ok(pdf)
    };
    tokio::time::timeout(std::time::Duration::from_secs(8), operation)
        .await
        .map_err(|_| unavailable())?
}
#[cfg(test)]
mod tests {
    #[test]
    fn checked_high_water_covers_loaded_ids_and_writer_objects() {
        let mut doc = lopdf::Document::new();
        doc.max_id = 1;
        doc.objects.insert((50, 0), lopdf::Object::Null);
        assert_eq!(super::allocation_high_water(&doc).unwrap(), 50);
        for high in [u32::MAX, u32::MAX - 1, u32::MAX - 4] {
            doc.max_id = high;
            assert!(super::allocation_high_water(&doc).is_err());
        }
        doc.max_id = u32::MAX - 5;
        assert!(super::allocation_high_water(&doc).is_ok());
    }
    #[test]
    #[ignore]
    fn invoice_pdf_worker() {
        super::worker();
    }
}
