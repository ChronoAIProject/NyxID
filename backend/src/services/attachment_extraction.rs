//! Bounded, killable parsing of untrusted uploads. No parser diagnostics escape.
use crate::errors::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use std::{
    io::{Cursor, Read, Write},
    process::Stdio,
    sync::LazyLock,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Semaphore,
};

mod ephemeral;
mod pdf_forms;
mod pdf_metrics;
mod pdf_resources;
#[cfg(test)]
pub(crate) mod pdf_resources_tests;
mod pdf_text;
pub(crate) use ephemeral::extract_ephemeral;

pub const MAX_BYTES: usize = nyxid_machine::MAX_ATTACHMENT_UPLOAD_BYTES;
pub(crate) const MAX_PDF_PAGES: usize = 200;
const MAX_TEXT: usize = 1_000_000;
const MAX_EXPANDED: u64 = 40 * 1024 * 1024;
const MAX_OUTPUT: usize = 8 * 1024 * 1024;
const MAX_EXTENSION_HINT_BYTES: usize = 20;
static WORKERS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(2));

#[derive(Clone, Serialize, Deserialize)]
pub struct Section {
    pub offset: usize,
    pub label: String,
}
#[derive(Serialize, Deserialize)]
pub struct Extracted {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf: Option<crate::models::assistant_upload::PdfCoverage>,
    pub content_type: String,
    pub text: String,
    pub sections: Vec<Section>,
}

impl Drop for Extracted {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.text.zeroize();
        for section in &mut self.sections {
            section.label.zeroize();
        }
    }
}

fn document_read_error(error: std::io::Error) -> AppError {
    match error.kind() {
        std::io::ErrorKind::OutOfMemory => AppError::AttachmentExtractionUnavailable,
        _ => malformed(),
    }
}

/// A worker failure is retryable for the caller. The log names only the failed
/// step and an error kind or exit status, never document content.
fn worker_unavailable(stage: &'static str, detail: impl std::fmt::Display) -> AppError {
    tracing::warn!(stage, detail = %detail, "Attachment extraction worker failed");
    AppError::AttachmentExtractionUnavailable
}

fn bad(message: &'static str) -> AppError {
    AppError::BadRequest(message.into())
}
fn malformed() -> AppError {
    bad("Malformed or unsupported attachment. Use PDF, DOCX, UTF-8 text, PNG, JPEG, GIF or WebP.")
}

// Content/encoding failures belong to one page. Resource failures must never
// become a successful partial document, including reads of an earlier page.
#[derive(Debug)]
enum PdfError {
    Unread,
    Limit(AppError),
}

impl std::fmt::Display for PdfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unread => f.write_str("Unread PDF page"),
            Self::Limit(error) => error.fmt(f),
        }
    }
}

type PdfResult<T> = Result<T, PdfError>;

fn pdf_unread() -> PdfError {
    PdfError::Unread
}

fn pdf_limit() -> PdfError {
    PdfError::Limit(bad("PDF exceeds the text or Form resource limit."))
}

#[derive(Default)]
struct PdfTextBudget(usize);

impl PdfTextBudget {
    fn charge(&mut self, chars: usize) -> PdfResult<()> {
        self.0 = self.0.saturating_add(chars);
        if self.0 > MAX_TEXT {
            return Err(PdfError::Limit(bad(
                "Document exceeds one million extracted characters.",
            )));
        }
        Ok(())
    }
}

/// PDFs can consist entirely of UTF-8 bytes; recognize their structure before
/// treating a tool download as generic text.
pub(crate) fn is_pdf(bytes: &[u8]) -> bool {
    bytes.starts_with(b"%PDF-")
}

// ZIP local-file, empty-archive and spanned-archive signatures. A two-byte
// prefix also matches ordinary UTF-8 text beginning with "PK".
fn is_zip(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"PK\x05\x06")
        || bytes.starts_with(b"PK\x07\x08")
}

/// Filename is only a hint for text dialects; every hinted structure is validated.
#[cfg(test)]
fn parse(bytes: &[u8], extension: &str) -> AppResult<Extracted> {
    parse_document(bytes, extension, None)
}

fn parse_document(
    bytes: &[u8],
    extension: &str,
    requested_page: Option<usize>,
) -> AppResult<Extracted> {
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return Err(bad("Upload must contain 1 byte to 20 MiB."));
    }
    if let Ok(format) = image::guess_format(bytes) {
        let mime = match format {
            image::ImageFormat::Png => "image/png",
            image::ImageFormat::Jpeg => "image/jpeg",
            image::ImageFormat::Gif => "image/gif",
            image::ImageFormat::WebP => "image/webp",
            _ => return Err(malformed()),
        };
        let reader = image::ImageReader::with_format(Cursor::new(bytes), format);
        let (w, h) = reader.into_dimensions().map_err(|_| malformed())?;
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 32_000_000 {
            return Err(bad("Image exceeds 32 million pixels."));
        }
        // Full decoding verifies the raster, with a bounded allocation budget.
        let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(192 * 1024 * 1024);
        reader.limits(limits);
        reader.decode().map_err(|_| malformed())?;
        return Ok(Extracted {
            pdf: None,
            content_type: mime.into(),
            text: String::new(),
            sections: vec![],
        });
    }
    if is_pdf(bytes) {
        let mut document = lopdf::Document::load_mem(bytes).map_err(|_| malformed())?;
        if document.is_encrypted() {
            return Err(bad(
                "Encrypted PDFs are not supported. Export an unencrypted copy.",
            ));
        }
        let pages = document.get_pages();
        if pages.is_empty() {
            return Err(malformed());
        }
        if pages.len() > MAX_PDF_PAGES {
            return Err(bad("PDF must contain at most 200 pages."));
        }
        let unread_resources = pdf_resources::normalize(&mut document, &pages);
        let mut out = Extracted {
            pdf: None,
            content_type: "application/pdf".into(),
            text: String::new(),
            sections: vec![],
        };
        let mut coverage = crate::models::assistant_upload::PdfCoverage::default();
        let mut chars = 0;
        let mut budget = PdfTextBudget::default();
        let mut requested_error = None;
        for (page, object_id) in &pages {
            let extracted = if unread_resources.contains(object_id) {
                Err(pdf_unread())
            } else {
                pdf_text::page_text_bounded(&document, *page, *object_id, &mut budget)
            };
            let (text, unread) = match extracted {
                Ok(text) => (text, false),
                Err(PdfError::Unread) => (String::new(), true),
                Err(PdfError::Limit(error)) => return Err(error),
            };
            if text.chars().any(|c| !c.is_whitespace()) {
                coverage.text_pages.push(*page);
            } else {
                if requested_page == Some(*page as usize) {
                    requested_error = Some(if unread {
                        malformed()
                    } else {
                        ephemeral::textless_page(&document, *object_id)?
                    });
                }
                coverage.unread_pages.push(*page);
            }
            out.sections.push(Section {
                offset: chars,
                label: format!("Page {page}"),
            });
            chars += text.chars().count() + 1;
            if chars > MAX_TEXT {
                return Err(bad("Document exceeds one million extracted characters."));
            }
            out.text.push_str(&text);
            out.text.push('\n');
            budget.charge(1).map_err(|error| match error {
                PdfError::Limit(error) => error,
                PdfError::Unread => malformed(),
            })?;
        }
        if let Some(error) = requested_error {
            return Err(error);
        }
        coverage.classification = if coverage.text_pages.is_empty() {
            "no_text"
        } else if coverage.unread_pages.is_empty() {
            "text"
        } else {
            "mixed"
        }
        .into();
        out.pdf = Some(coverage);
        return Ok(out);
    }
    if is_zip(bytes) {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| malformed())?;
        if archive.len() > 1000 {
            return Err(bad("DOCX contains too many ZIP entries."));
        }
        archive
            .validate_header_consistency()
            .map_err(|_| malformed())?;
        let mut remaining = MAX_EXPANDED;
        let mut word = None;
        let mut types = None;
        for index in 0..archive.len() {
            let mut file = archive
                .by_index(index)
                .map_err(|_| bad("Encrypted or malformed DOCX. Export an unencrypted copy."))?;
            if file.encrypted() {
                return Err(bad("Encrypted DOCX is not supported."));
            }
            if file.size() > remaining {
                return Err(bad("DOCX exceeds the 40 MiB decompression limit."));
            }
            let name = file.name().map_err(|_| malformed())?.into_owned();
            let mut expanded = Vec::new();
            (&mut file)
                .take(remaining + 1)
                .read_to_end(&mut expanded)
                .map_err(document_read_error)?;
            if expanded.len() as u64 > remaining {
                return Err(bad("DOCX exceeds the 40 MiB decompression limit."));
            }
            remaining -= expanded.len() as u64;
            match name.as_str() {
                "word/document.xml" if word.is_some() => return Err(malformed()),
                "[Content_Types].xml" if types.is_some() => return Err(malformed()),
                "word/document.xml" => word = Some(expanded),
                "[Content_Types].xml" => types = Some(expanded),
                _ => {}
            }
        }

        let types = types.ok_or_else(malformed)?;
        let mut types_reader = quick_xml::Reader::from_reader(types.as_slice());
        let mut declared = false;
        let mut types_root = false;
        let mut structure = XmlStructure::default();
        loop {
            use quick_xml::events::Event;
            let event = types_reader.read_event().map_err(|_| malformed())?;
            structure.check(&event)?;
            match event {
                Event::DocType(_) => return Err(malformed()),
                Event::Start(e) if !types_root => {
                    if e.local_name().as_ref() != "Types" {
                        return Err(malformed());
                    }
                    types_root = true;
                }
                Event::Empty(e) | Event::Start(e) if e.local_name().as_ref() == "Override" => {
                    let attributes = e
                        .attributes()
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|_| malformed())?;
                    declared |= attributes.iter().any(|a| a.key.as_ref() == "PartName" && a.value == "/word/document.xml")
                        && attributes.iter().any(|a| a.key.as_ref() == "ContentType" && a.value == "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml");
                }
                Event::Eof => break,
                _ => {}
            }
        }
        if !types_root || !declared {
            return Err(malformed());
        }
        let word = word.ok_or_else(malformed)?;
        let mut reader = quick_xml::Reader::from_reader(word.as_slice());
        let mut text = String::new();
        let mut sections = vec![Section {
            offset: 0,
            label: "Document".into(),
        }];
        let mut document = false;
        let mut in_run = false;
        let mut in_text = false;
        let mut chars = 0;
        let mut structure = XmlStructure::default();
        loop {
            use quick_xml::events::Event;
            let event = reader.read_event().map_err(|_| malformed())?;
            structure.check(&event)?;
            match event {
                Event::DocType(_) => return Err(malformed()),
                Event::Start(e) if !document => {
                    if e.local_name().as_ref() != "document" {
                        return Err(malformed());
                    }
                    document = true;
                }
                Event::Start(e) if e.local_name().as_ref() == "r" => in_run = true,
                Event::End(e) if e.local_name().as_ref() == "r" => in_run = false,
                Event::Start(e) if e.local_name().as_ref() == "t" => in_text = true,
                Event::End(e) if e.local_name().as_ref() == "t" => in_text = false,
                Event::Start(e) | Event::Empty(e)
                    if in_run && matches!(e.local_name().as_ref(), "tab" | "br" | "cr") =>
                {
                    text.push(if e.local_name().as_ref() == "tab" {
                        '\t'
                    } else {
                        '\n'
                    });
                    chars += 1;
                }
                Event::Text(e) if in_text => {
                    let decoded = e.xml10_content();
                    chars += decoded.chars().count();
                    text.push_str(&decoded);
                }
                Event::CData(e) if in_text => {
                    let decoded = e.xml10_content();
                    chars += decoded.chars().count();
                    text.push_str(&decoded);
                }
                Event::GeneralRef(e) if in_text => {
                    let name = e.as_ref();
                    let escaped = format!("&{name};");
                    let value = quick_xml::escape::unescape(&escaped).map_err(|_| malformed())?;
                    chars += value.chars().count();
                    text.push_str(&value);
                }
                Event::End(e) if e.local_name().as_ref() == "p" => {
                    text.push('\n');
                    chars += 1;
                    // Coarse paragraph sections keep metadata bounded on large documents.
                    if sections.len() < 200 && chars >= sections.last().unwrap().offset + 5000 {
                        sections.push(Section {
                            offset: chars,
                            label: format!("Section {}", sections.len() + 1),
                        });
                    }
                }
                Event::Eof => break,
                _ => {}
            }
            if chars > MAX_TEXT {
                return Err(bad("Document exceeds one million extracted characters."));
            }
        }
        if !document {
            return Err(malformed());
        }
        return Ok(Extracted {
            pdf: None,
            content_type: "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                .into(),
            text,
            sections,
        });
    }
    // Claimed binary formats cannot become text just because their spoof is UTF-8.
    if matches!(
        extension,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "pdf" | "docx"
    ) {
        return Err(malformed());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| malformed())?;
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(malformed());
    }
    if text.chars().count() > MAX_TEXT {
        return Err(bad("Document exceeds one million extracted characters."));
    }
    let mime = match extension {
        "json" => {
            let _: serde_json::Value =
                serde_json::from_str(text).map_err(|_| bad("Invalid JSON document."))?;
            "application/json"
        }
        "csv" => {
            for row in csv::ReaderBuilder::new()
                .has_headers(false)
                .from_reader(bytes)
                .records()
            {
                row.map_err(|_| bad("Invalid CSV document."))?;
            }
            "text/csv"
        }
        "md" | "markdown" => "text/markdown",
        "txt" | "text" | "" => "text/plain",
        _ => return Err(malformed()),
    };
    Ok(Extracted {
        pdf: None,
        content_type: mime.into(),
        text: text.into(),
        sections: vec![Section {
            offset: 0,
            label: "Document".into(),
        }],
    })
}

// quick-xml checks matching end tags, but an EOF alone does not reject an
// unclosed document or multiple roots. Enforce those document boundaries too.
#[derive(Default)]
struct XmlStructure {
    depth: usize,
    closed: bool,
}

impl XmlStructure {
    fn check(&mut self, event: &quick_xml::events::Event<'_>) -> AppResult<()> {
        use quick_xml::events::Event;
        match event {
            Event::Start(_) | Event::Empty(_) if self.closed => return Err(malformed()),
            Event::Start(_) => self.depth += 1,
            Event::Empty(_) if self.depth == 0 => self.closed = true,
            Event::End(_) => {
                self.depth = self.depth.checked_sub(1).ok_or_else(malformed)?;
                self.closed = self.depth == 0;
            }
            Event::Text(text)
                if self.depth == 0 && !text.as_bytes().iter().all(u8::is_ascii_whitespace) =>
            {
                return Err(malformed());
            }
            Event::Eof if self.depth != 0 || !self.closed => return Err(malformed()),
            Event::DocType(_) => return Err(malformed()),
            _ => {}
        }
        Ok(())
    }
}

/// Worker protocol: extension line then raw bytes; JSON response, never parser stderr.
#[derive(Serialize)]
#[serde(untagged)]
enum WorkerOutput {
    Document(Extracted),
    Page(ephemeral::EphemeralPage),
}

pub fn worker() {
    let result = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("worker runtime")
        .block_on(async {
            tokio::task::spawn_blocking(|| {
                let mut input = zeroize::Zeroizing::new(Vec::new());
                std::io::stdin()
                    .take((MAX_BYTES + 33) as u64)
                    .read_to_end(&mut input)
                    .map_err(|_| AppError::AttachmentExtractionUnavailable)?;
                let split = input
                    .iter()
                    .position(|b| *b == b'\n')
                    .filter(|n| *n <= MAX_EXTENSION_HINT_BYTES)
                    .ok_or_else(malformed)?;
                let extension = std::str::from_utf8(&input[..split]).map_err(|_| malformed())?;
                let bytes = &input[split + 1..];
                if let Ok(cursor) = std::env::var("NYX_ATTACHMENT_PAGE") {
                    let (page, chunk) = cursor.split_once('/').ok_or_else(malformed)?;
                    let page = page.parse().map_err(|_| malformed())?;
                    let chunk = chunk.parse().map_err(|_| malformed())?;
                    ephemeral::read(bytes, extension, page, chunk).map(WorkerOutput::Page)
                } else {
                    parse_document(bytes, extension, None).map(WorkerOutput::Document)
                }
            })
            .await
        });
    let response: Result<WorkerOutput, String> = match result {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(AppError::BadRequest(message))) => Err(message),
        // Only parser refusals are valid error replies. The parent handles worker
        // failures and logs the exit code: 2 = extraction failed without a
        // document refusal, 3 = the parsing task panicked.
        Ok(Err(_)) => std::process::exit(2),
        Err(_) => std::process::exit(3),
    };
    // Prefix also lets the test harness invoke the same worker without an extra binary.
    let _ = std::io::stdout().write_all(b"NYX_ATTACHMENT\n");
    let _ = serde_json::to_writer(std::io::stdout(), &response);
}

pub async fn extract(bytes: Vec<u8>, extension: String) -> AppResult<Extracted> {
    extract_deadline(bytes, extension, Duration::from_secs(8)).await
}
async fn extract_deadline(
    bytes: Vec<u8>,
    extension: String,
    deadline: Duration,
) -> AppResult<Extracted> {
    run_worker(bytes, extension, deadline, None).await
}

async fn run_worker<T: serde::de::DeserializeOwned + Send + 'static>(
    bytes: Vec<u8>,
    extension: String,
    deadline: Duration,
    cursor: Option<(usize, usize)>,
) -> AppResult<T> {
    if bytes.len() > MAX_BYTES {
        return Err(bad("Attachment exceeds 20 MiB."));
    }
    // The display filename may have a long Unicode suffix. Bound the worker
    // hint without turning an unknown suffix into the empty/plain-text hint.
    let extension =
        if extension.len() > MAX_EXTENSION_HINT_BYTES || extension.chars().any(char::is_control) {
            "unsupported".into()
        } else {
            extension
        };
    let bytes = zeroize::Zeroizing::new(bytes);
    let _permit = WORKERS.acquire().await.map_err(|_| malformed())?;
    let executable = std::env::current_exe()
        .map_err(|error| worker_unavailable("locate", format_args!("{:?}", error.kind())))?;
    #[cfg(target_os = "linux")]
    let address_space: libc::rlim_t = 1024 * 1024 * 1024;
    // Budget separately for the re-executed test image, including coverage builds.
    // The on-disk length includes debug sections, so this allowance is test-only.
    #[cfg(all(test, target_os = "linux"))]
    let address_space = {
        let image_bytes = executable
            .metadata()
            .map_err(|_| AppError::AttachmentExtractionUnavailable)?
            .len() as libc::rlim_t;
        let mut inherited = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if unsafe { libc::getrlimit(libc::RLIMIT_AS, &mut inherited) } != 0 {
            return Err(AppError::AttachmentExtractionUnavailable);
        }
        address_space
            .saturating_add(image_bytes)
            .min(inherited.rlim_cur)
    };
    let mut command = tokio::process::Command::new(executable);
    #[cfg(not(test))]
    command.arg("--attachment-worker");
    #[cfg(test)]
    command.args([
        "--ignored",
        "--exact",
        "services::attachment_extraction::tests::attachment_worker",
        "--nocapture",
    ]);
    command
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some((page, chunk)) = cursor {
        command.env("NYX_ATTACHMENT_PAGE", format!("{page}/{chunk}"));
    }
    // Keep glibc's per-thread arena reservations from crowding the instrumented test binary under RLIMIT_AS.
    #[cfg(all(test, target_os = "linux", target_env = "gnu"))]
    command.env("MALLOC_ARENA_MAX", "1");
    #[cfg(unix)]
    unsafe {
        command.pre_exec(move || {
            // Only async-signal-safe syscalls between fork and exec.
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
    let mut child = command
        .spawn()
        .map_err(|error| worker_unavailable("spawn", format_args!("{:?}", error.kind())))?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let operation = async {
        let send = async move {
            stdin.write_all(extension.as_bytes()).await?;
            stdin.write_all(b"\n").await?;
            stdin.write_all(&bytes).await?;
            stdin.shutdown().await?;
            drop(stdin);
            Ok::<_, std::io::Error>(())
        };
        let receive = async {
            let mut result = zeroize::Zeroizing::new(Vec::new());
            stdout
                .take((MAX_OUTPUT + 1) as u64)
                .read_to_end(&mut result)
                .await?;
            Ok::<_, std::io::Error>(result)
        };
        let output = match tokio::try_join!(send, receive) {
            Ok((_, output)) => output,
            Err(error) => {
                // A broken pipe usually means the worker died; report its status
                // too. Dropping the child kills a worker that is still running.
                let status =
                    match tokio::time::timeout(Duration::from_millis(500), child.wait()).await {
                        Ok(Ok(status)) => status.to_string(),
                        _ => "still running".to_owned(),
                    };
                return Err(worker_unavailable(
                    "exchange",
                    format_args!("{:?}, worker {status}", error.kind()),
                ));
            }
        };
        let status = child
            .wait()
            .await
            .map_err(|error| worker_unavailable("wait", format_args!("{:?}", error.kind())))?;
        if output.len() > MAX_OUTPUT {
            return Err(bad(
                "Document exceeds extraction limits. Export a smaller document.",
            ));
        }
        if !status.success() {
            return Err(worker_unavailable("exit", status));
        }
        // Decode away from the async executor too; only bounded output crosses back.
        tokio::task::spawn_blocking(move || {
            let marker = b"NYX_ATTACHMENT\n";
            let start = output
                .windows(marker.len())
                .position(|w| w == marker)
                .ok_or_else(|| worker_unavailable("protocol", "missing response marker"))?
                + marker.len();
            let mut stream = serde_json::Deserializer::from_slice(&output[start..])
                .into_iter::<Result<T, String>>();
            stream
                .next()
                .ok_or_else(|| worker_unavailable("protocol", "empty response"))?
                .map_err(|_| worker_unavailable("protocol", "unreadable response"))?
                .map_err(AppError::BadRequest)
        })
        .await
        .map_err(|_| worker_unavailable("decode", "task failed"))?
    };
    match tokio::time::timeout(deadline, operation).await {
        Ok(result) => result,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(bad(
                "Document extraction timed out. Export a smaller or simpler document.",
            ))
        }
    }
}

#[cfg(test)]
fn docx_fixture(data: &[u8]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    writer.start_file("[Content_Types].xml", options).unwrap();
    writer.write_all(br#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#).unwrap();
    writer.start_file("_rels/.rels", options).unwrap();
    writer.write_all(br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#).unwrap();
    writer.start_file("word/document.xml", options).unwrap();
    writer.write_all(data).unwrap();
    writer.finish().unwrap().into_inner()
}

#[cfg(test)]
fn word_run_fixture(repetitions: usize) -> (Vec<u8>, String) {
    let paragraphs = r#"<w:p><w:pPr><w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs></w:pPr><w:r><w:t xml:space="preserve">  Alpha &amp; 中文</w:t><w:tab/><w:t>Beta</w:t><w:br/><w:t>Gamma</w:t><w:cr/><w:t>Delta <![CDATA[<&amp;> 中文]]></w:t></w:r><w:r><w:instrText><![CDATA[ignored instruction]]></w:instrText></w:r></w:p><w:p><w:r><w:t>Second</w:t><w:tab></w:tab><w:t>line</w:t><w:br></w:br><w:t>next</w:t><w:cr></w:cr><w:t>last</w:t></w:r></w:p>"#;
    let document = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{}</w:body></w:document>"#,
        paragraphs.repeat(repetitions)
    );
    (
        docx_fixture(document.as_bytes()),
        "  Alpha & 中文\tBeta\nGamma\nDelta <&amp;> 中文\nSecond\tline\nnext\nlast\n"
            .repeat(repetitions),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "subprocess entrypoint for isolated extraction"]
    fn attachment_worker() {
        worker();
    }
    #[test]
    fn rejects_spoofed_and_oversized_files() {
        assert!(parse(b"not png", "png").is_err());
        assert!(parse(b"PK fake", "docx").is_err());
        assert!(parse(&vec![b'a'; MAX_BYTES + 1], "txt").is_err());
        assert!(parse(b"a\0b", "txt").is_err());
        assert!(parse(b"{no}", "json").is_err());
        assert!(parse(b"<svg/>", "svg").is_err());
    }

    #[tokio::test]
    async fn word_runs_preserve_separators_and_literal_cdata_in_shared_worker() {
        let (bytes, expected) = word_run_fixture(1);
        let result = extract(bytes, "docx".into()).await.unwrap();
        assert_eq!(result.text, expected);
        assert_eq!(result.sections.len(), 1);
        assert_eq!(result.sections[0].offset, 0);
    }

    #[tokio::test]
    async fn pk_prefixed_text_keeps_dialect_and_declared_format_validation() {
        let source = "PK résumé 中文\n";
        for (extension, mime) in [
            ("", "text/plain"),
            ("txt", "text/plain"),
            ("text", "text/plain"),
            ("md", "text/markdown"),
            ("markdown", "text/markdown"),
            ("csv", "text/csv"),
        ] {
            let parsed = parse(source.as_bytes(), extension).unwrap();
            assert_eq!(parsed.content_type, mime);
            assert_eq!(parsed.text, source);
        }
        assert_eq!(parse(b"PK", "txt").unwrap().text, "PK");
        assert_eq!(
            extract(source.as_bytes().to_vec(), "txt".into())
                .await
                .unwrap()
                .text,
            source
        );
        for extension in ["docx", "pdf", "png", "json", "unknown"] {
            assert!(parse(source.as_bytes(), extension).is_err());
        }
        for signature in [b"PK\x03\x04", b"PK\x05\x06", b"PK\x07\x08"] {
            assert!(parse(signature, "docx").is_err());
            assert!(parse(signature, "txt").is_err());
        }
    }

    #[test]
    fn word_separators_and_cdata_count_toward_unicode_limits_and_section_offsets() {
        let prefix = "中".repeat(4997);
        let document = format!(
            "<w:document><w:p><w:r><w:t>{prefix}</w:t><w:tab/><w:t><![CDATA[甲]]></w:t></w:r></w:p><w:p><w:r><w:t>end</w:t></w:r></w:p></w:document>"
        );
        let parsed = parse(&docx_fixture(document.as_bytes()), "docx").unwrap();
        assert_eq!(parsed.text, format!("{prefix}\t甲\nend\n"));
        assert_eq!(parsed.sections.len(), 2);
        assert_eq!(parsed.sections[1].offset, 5000);

        let prefix = "中".repeat(MAX_TEXT - 4);
        for (extra, accepted) in [
            ("", true),
            ("<w:tab/>", false),
            ("<w:t><![CDATA[甲]]></w:t>", false),
        ] {
            let document = format!(
                "<w:document><w:p><w:r><w:t><![CDATA[{prefix}]]></w:t><w:tab/><w:br/><w:cr/>{extra}</w:r></w:p></w:document>"
            );
            let result = parse(&docx_fixture(document.as_bytes()), "docx");
            if accepted {
                assert_eq!(result.unwrap().text.chars().count(), MAX_TEXT);
            } else {
                assert!(result.err().unwrap().to_string().contains("one million"));
            }
        }
    }
    #[tokio::test]
    async fn worker_failures_are_retryable_and_malformed_documents_keep_their_error() {
        assert!(matches!(
            document_read_error(std::io::ErrorKind::OutOfMemory.into()),
            AppError::AttachmentExtractionUnavailable
        ));
        let error = extract(b"PK fake".to_vec(), "docx".into())
            .await
            .err()
            .unwrap();
        assert_eq!(error.to_string(), malformed().to_string());
        assert_eq!(error.status_code(), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(
            AppError::AttachmentExtractionUnavailable.status_code(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn isolated_extraction_and_timeout_release_worker() {
        assert_eq!(
            extract(b"hello".to_vec(), "txt".into()).await.unwrap().text,
            "hello"
        );
        let error = extract_deadline(vec![b'a'; 900_000], "txt".into(), Duration::ZERO)
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("timed out"));
        assert!(
            extract(b"after timeout".to_vec(), "txt".into())
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn long_unicode_hints_validate_rasters_without_admitting_unknown_text_formats() {
        let png = include_bytes!("../../tests/fixtures/generated-artifacts/blue.png");
        for hint in [
            "归档收据原始凭证".to_owned(),
            "x".repeat(21),
            "bad\nhint".into(),
        ] {
            assert_eq!(
                extract(png.to_vec(), hint.clone())
                    .await
                    .unwrap()
                    .content_type,
                "image/png"
            );
            assert!(
                extract(b"ordinary UTF-8 text".to_vec(), hint.clone())
                    .await
                    .is_err()
            );
            assert!(
                extract(br#"{"valid":"JSON"}"#.to_vec(), hint.clone())
                    .await
                    .is_err()
            );
            assert!(extract(vec![0, 255, 0, 255], hint).await.is_err());
        }
        assert_eq!(
            extract(b"still supported".to_vec(), "txt".into())
                .await
                .unwrap()
                .content_type,
            "text/plain"
        );
    }
    #[test]
    fn encrypted_pdf_and_malformed_pdf_are_rejected() {
        use lopdf::{
            Document, EncryptionState, EncryptionVersion, Object, Permissions, dictionary,
        };
        let mut pdf = Document::with_version("1.5");
        let pages_id = pdf.new_object_id();
        let page_id = pdf.add_object(dictionary! {"Type"=>"Page","Parent"=>pages_id,"MediaBox"=>vec![0.into(),0.into(),100.into(),100.into()]});
        pdf.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! {"Type"=>"Pages","Kids"=>vec![page_id.into()],"Count"=>1},
            ),
        );
        let catalog = pdf.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages_id});
        pdf.trailer.set("Root", catalog);
        pdf.trailer.set(
            "ID",
            vec![
                Object::string_literal("upload-test"),
                Object::string_literal("upload-test"),
            ],
        );
        let encryption = EncryptionState::try_from(EncryptionVersion::V2 {
            document: &pdf,
            owner_password: "owner",
            user_password: "secret",
            key_length: 128,
            permissions: Permissions::empty(),
        })
        .unwrap();
        pdf.encrypt(&encryption).unwrap();
        let mut bytes = Vec::new();
        pdf.save_to(&mut bytes).unwrap();
        let error = parse(&bytes, "pdf").err().unwrap();
        assert!(error.to_string().contains("Encrypted"), "{error}");
        assert!(parse(b"%PDF-1.7 corrupt", "pdf").is_err());
    }
    #[test]
    fn docx_requires_utf8_and_preserves_unicode_and_references() {
        let document = "<w:document><w:p><w:r><w:t>猫&amp;&#xE9;<![CDATA[<犬>]]></w:t></w:r></w:p></w:document>";
        let result = parse(&docx_fixture(document.as_bytes()), "docx").unwrap();
        assert_eq!(result.text.trim_end(), "猫&é<犬>");
        // A malformed attribute outside a text run still invalidates the XML.
        let malformed = b"<w:document><w:p id='\xff'><w:t>ok</w:t></w:p></w:document>";
        assert!(parse(&docx_fixture(malformed), "docx").is_err());
    }

    #[test]
    fn docx_expansion_is_bounded_and_entities_are_not_resolved() {
        assert!(
            parse(
                &docx_fixture(&vec![b'a'; MAX_EXPANDED as usize + 1]),
                "docx"
            )
            .is_err()
        );
        assert!(
            parse(
                &docx_fixture(b"<!DOCTYPE a SYSTEM 'file:///private'><a/>"),
                "docx"
            )
            .is_err()
        );
        assert!(parse(&docx_fixture(b"<w:document><w:p><w:t>unclosed"), "docx").is_err());
        assert!(
            parse(
                &docx_fixture(b"<w:document></w:document><w:document/>"),
                "docx"
            )
            .is_err()
        );
        assert_eq!(
            parse(
                &docx_fixture(b"<w:document><w:p><w:t>Hello &amp; bye</w:t></w:p></w:document>"),
                "docx"
            )
            .unwrap()
            .text,
            "Hello & bye\n"
        );
    }
}

#[cfg(test)]
pub(crate) fn pdf_fixture(text: &[Option<&str>], rotation: i64) -> Vec<u8> {
    use lopdf::{
        Document, Object, Stream,
        content::{Content, Operation},
        dictionary,
    };
    let mut pdf = Document::with_version("1.5");
    let pages_id = pdf.new_object_id();
    let font =
        pdf.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"});
    let raster = pdf.add_object(Stream::new(dictionary! {"Type"=>"XObject","Subtype"=>"Image","Width"=>16,"Height"=>16,"ColorSpace"=>"DeviceRGB","BitsPerComponent"=>8}, vec![80; 16*16*3]));
    let mut kids = Vec::new();
    for value in text {
        let mut operations = vec![
            Operation::new("q", vec![]),
            Operation::new(
                "cm",
                vec![
                    200.into(),
                    0.into(),
                    0.into(),
                    150.into(),
                    20.into(),
                    20.into(),
                ],
            ),
            Operation::new("Do", vec![Object::Name(b"Im0".to_vec())]),
            Operation::new("Q", vec![]),
        ];
        if let Some(text) = value {
            operations.extend([
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
                Operation::new("Td", vec![20.into(), 200.into()]),
                Operation::new("Tj", vec![Object::string_literal(*text)]),
                Operation::new("ET", vec![]),
            ]);
        }
        let content = pdf.add_object(Stream::new(
            dictionary! {},
            Content { operations }.encode().unwrap(),
        ));
        let page = pdf.add_object(dictionary! {"Type"=>"Page","Parent"=>pages_id,"MediaBox"=>vec![0.into(),0.into(),300.into(),400.into()],"Rotate"=>rotation,"Contents"=>content,"Resources"=>dictionary!{"Font"=>dictionary!{"F1"=>font},"XObject"=>dictionary!{"Im0"=>raster}}});
        kids.push(page.into());
    }
    pdf.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {"Type"=>"Pages","Kids"=>kids,"Count"=>text.len() as i64}),
    );
    let catalog = pdf.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages_id});
    pdf.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    pdf.save_to(&mut bytes).unwrap();
    bytes
}

#[cfg(test)]
mod pdf_classification_tests {
    use super::*;
    #[test]
    fn pdf_classifies_page_spans_including_whitespace_and_preserves_text() {
        for (pages, class, text_pages, unread) in [
            (vec![None, None], "no_text", vec![], vec![1, 2]),
            (vec![Some("  "), None], "no_text", vec![], vec![1, 2]),
            (vec![Some("invoice"), None], "mixed", vec![1], vec![2]),
            (
                vec![Some("first"), Some("second")],
                "text",
                vec![1, 2],
                vec![],
            ),
        ] {
            let parsed = parse(&pdf_fixture(&pages, 90), "pdf").unwrap();
            let pdf = parsed.pdf.as_ref().unwrap();
            assert_eq!(pdf.classification, class);
            assert_eq!(pdf.text_pages, text_pages);
            assert_eq!(pdf.unread_pages, unread);
            assert_eq!(parsed.sections.len(), pages.len());
            for text in pages.into_iter().flatten() {
                assert!(parsed.text.contains(text));
            }
        }
    }
    #[test]
    fn pdf_page_limit_is_enforced_before_extraction() {
        assert!(parse(&pdf_fixture(&vec![None; 201], 0), "pdf").is_err());
    }
}

#[cfg(test)]
crate::api_docs::secret_trait_tests::assert_not_impl!(Extracted, std::fmt::Debug);

#[cfg(test)]
crate::api_docs::secret_trait_tests::assert_not_impl!(Extracted, std::fmt::Display);
