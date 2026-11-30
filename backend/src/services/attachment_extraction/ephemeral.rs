//! Record-bound reads return one slice over the worker pipe. The parser never
//! receives provider identifiers, credentials, a display name, or a file path.
use super::*;

const CHARS_PER_CHUNK: usize = 1024;
const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";

#[derive(Serialize, Deserialize)]
pub(crate) struct EphemeralPage {
    pub text: String,
    pub page: usize,
    pub total_pages: usize,
    pub chunk: usize,
    pub total_chunks: usize,
    pub has_more: bool,
}

pub(crate) async fn extract_ephemeral(
    bytes: Vec<u8>,
    extension: String,
    page: usize,
    chunk: usize,
) -> AppResult<EphemeralPage> {
    if bytes.len() > MAX_BYTES {
        return Err(bad("FILE_TOO_LARGE"));
    }
    if page == 0 || chunk == 0 {
        return Err(bad("PAGE_OUT_OF_RANGE"));
    }
    run_worker(
        bytes,
        extension,
        Duration::from_secs(8),
        Some((page, chunk)),
    )
    .await
    .map_err(public_error)
}

fn public_error(error: AppError) -> AppError {
    let AppError::BadRequest(message) = error else {
        return bad("TEXT_EXTRACTION_FAILED");
    };
    match message.as_str() {
        "OCR_REQUIRED" | "NO_TEXT_FOUND" | "PAGE_OUT_OF_RANGE" | "UNSUPPORTED_MEDIA_TYPE" => {
            AppError::BadRequest(message)
        }
        "PDF must contain at most 200 pages." => bad("PAGE_LIMIT_EXCEEDED"),
        "Document exceeds one million extracted characters." => bad("TEXT_LIMIT_EXCEEDED"),
        "DOCX exceeds the 40 MiB decompression limit."
        | "DOCX contains too many ZIP entries."
        | "PDF exceeds the text or Form resource limit." => bad("DOCUMENT_EXPANSION_LIMIT"),
        "Document extraction timed out. Export a smaller or simpler document." => bad("TIMEOUT"),
        _ => bad("TEXT_EXTRACTION_FAILED"),
    }
}

pub(super) fn textless_page(
    document: &lopdf::Document,
    id: lopdf::ObjectId,
) -> AppResult<AppError> {
    let bytes = document.get_page_content(id).map_err(|_| malformed())?;
    let content = lopdf::content::Content::decode(&bytes).map_err(|_| malformed())?;
    // An image, form or painted path may contain visible text with no text layer.
    let drawn = content.operations.iter().any(|op| {
        matches!(
            op.operator.as_str(),
            "Do" | "BI" | "sh" | "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*"
        )
    });
    Ok(bad(if drawn {
        "OCR_REQUIRED"
    } else {
        "NO_TEXT_FOUND"
    }))
}

pub(super) fn read(
    bytes: &[u8],
    extension: &str,
    page: usize,
    chunk: usize,
) -> AppResult<EphemeralPage> {
    let expected = match extension {
        "pdf" => "application/pdf",
        "docx" => DOCX,
        "txt" => "text/plain",
        _ => return Err(bad("UNSUPPORTED_MEDIA_TYPE")),
    };
    if bytes.is_empty() && extension == "txt" {
        return Err(bad("NO_TEXT_FOUND"));
    }
    if (is_pdf(bytes) && extension != "pdf") || (is_zip(bytes) && extension != "docx") {
        return Err(bad("UNSUPPORTED_MEDIA_TYPE"));
    }
    let parsed = parse_document(bytes, extension, Some(page))?;
    if parsed.content_type != expected {
        return Err(bad("UNSUPPORTED_MEDIA_TYPE"));
    }
    let chars = parsed.text.chars().count();
    let physical_pdf = parsed.pdf.is_some();
    let pages = if physical_pdf {
        parsed.sections.len()
    } else {
        chars.div_ceil(CHARS_PER_CHUNK)
    };
    if !physical_pdf && parsed.text.trim().is_empty() {
        return Err(bad("NO_TEXT_FOUND"));
    }
    if !(1..=pages).contains(&page) {
        return Err(bad("PAGE_OUT_OF_RANGE"));
    }
    let (start, end) = if physical_pdf {
        (
            parsed.sections[page - 1].offset,
            parsed.sections.get(page).map_or(chars, |s| s.offset),
        )
    } else {
        let start = (page - 1) * CHARS_PER_CHUNK;
        (start, chars.min(start + CHARS_PER_CHUNK))
    };
    let chunks = (end - start).div_ceil(CHARS_PER_CHUNK);
    if !(1..=chunks).contains(&chunk) {
        return Err(bad("PAGE_OUT_OF_RANGE"));
    }
    let offset = start + (chunk - 1) * CHARS_PER_CHUNK;
    let text = parsed
        .text
        .chars()
        .skip(offset)
        .take(CHARS_PER_CHUNK.min(end - offset))
        .collect();
    Ok(EphemeralPage {
        text,
        page,
        total_pages: pages,
        chunk,
        total_chunks: chunks,
        has_more: page < pages || chunk < chunks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error_code<T>(result: AppResult<T>) -> String {
        match result {
            Err(AppError::BadRequest(code)) => code,
            _ => panic!("expected a sanitized extraction error"),
        }
    }

    #[tokio::test]
    async fn word_run_fixtures_preserve_order_and_unicode_across_worker_pages() {
        let (bytes, expected) = word_run_fixture(24);
        let pages = expected.chars().count().div_ceil(CHARS_PER_CHUNK);
        assert!(pages > 1);
        let mut actual = String::new();
        for page in 1..=pages {
            let result = extract_ephemeral(bytes.clone(), "docx".into(), page, 1)
                .await
                .unwrap();
            assert_eq!((result.page, result.total_pages), (page, pages));
            assert_eq!((result.chunk, result.total_chunks), (1, 1));
            assert_eq!(result.has_more, page < pages);
            assert!(result.text.chars().count() <= CHARS_PER_CHUNK);
            actual.push_str(&result.text);
        }
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn pk_text_and_zip_signatures_keep_typed_worker_errors() {
        for source in ["PK", "PK résumé 中文\n"] {
            assert_eq!(
                extract_ephemeral(source.as_bytes().to_vec(), "txt".into(), 1, 1)
                    .await
                    .unwrap()
                    .text,
                source
            );
            for extension in ["docx", "pdf"] {
                assert_eq!(
                    error_code(
                        extract_ephemeral(source.as_bytes().to_vec(), extension.into(), 1, 1).await
                    ),
                    "TEXT_EXTRACTION_FAILED"
                );
            }
        }
        for signature in [b"PK\x03\x04", b"PK\x05\x06", b"PK\x07\x08"] {
            assert_eq!(
                error_code(read(signature, "txt", 1, 1)),
                "UNSUPPORTED_MEDIA_TYPE"
            );
            assert_eq!(
                error_code(extract_ephemeral(signature.to_vec(), "docx".into(), 1, 1).await),
                "TEXT_EXTRACTION_FAILED"
            );
        }
        for source in ["", " \n\t"] {
            assert_eq!(
                error_code(extract_ephemeral(source.as_bytes().to_vec(), "txt".into(), 1, 1).await),
                "NO_TEXT_FOUND"
            );
        }
        let empty = docx_fixture(b"<w:document><w:body><w:p><w:r><w:tab/><w:br/><w:cr/></w:r></w:p></w:body></w:document>");
        assert_eq!(
            error_code(extract_ephemeral(empty, "docx".into(), 1, 1).await),
            "NO_TEXT_FOUND"
        );
        let (word, _) = word_run_fixture(1);
        assert_eq!(
            error_code(extract_ephemeral(word, "txt".into(), 1, 1).await),
            "UNSUPPORTED_MEDIA_TYPE"
        );
        let document = format!(
            "<w:document><w:p><w:r><w:t><![CDATA[{}]]></w:t><w:tab/></w:r></w:p></w:document>",
            "中".repeat(MAX_TEXT - 1)
        );
        assert_eq!(
            error_code(
                extract_ephemeral(docx_fixture(document.as_bytes()), "docx".into(), 1, 1).await
            ),
            "TEXT_LIMIT_EXCEEDED"
        );
    }

    #[tokio::test]
    async fn physical_pdf_pages_preserve_english_paragraphs_and_cjk_mappings() {
        let paragraphs = ["Project Atlas", "Responsibilities", "Rust and MongoDB"];
        let mut document =
            lopdf::Document::load_mem(&pdf_fixture(&paragraphs.map(Some), 0)).unwrap();
        // Synthetic embedded ToUnicode map. Rendered glyph codes are A and B.
        let cmap = b"/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Test def\n/CMapType 2 def\n1 begincodespacerange\n<00> <FF>\nendcodespacerange\n2 beginbfchar\n<41> <4E2D>\n<42> <6587>\nendbfchar\nendcmap\nCMapName currentdict /CMap defineresource pop\nend\nend";
        let mut ordinary = Vec::new();
        document.save_to(&mut ordinary).unwrap();
        let start = std::time::Instant::now();
        for (index, paragraph) in paragraphs.iter().enumerate() {
            let result = extract_ephemeral(ordinary.clone(), "pdf".into(), index + 1, 1)
                .await
                .unwrap();
            assert_eq!(result.text.trim(), *paragraph);
            assert_eq!(
                (result.page, result.total_pages, result.total_chunks),
                (index + 1, 3, 1)
            );
            assert_eq!(result.has_more, index != 2);
        }
        assert!(start.elapsed() < Duration::from_secs(30));

        use lopdf::{Document, Object, Stream, dictionary};
        let mut chinese = Document::load_mem(&pdf_fixture(&[Some("AB")], 0)).unwrap();
        let mapping = chinese.add_object(Stream::new(dictionary! {}, cmap.to_vec()));
        let font = chinese
            .objects
            .values_mut()
            .find_map(|o| {
                o.as_dict_mut()
                    .ok()
                    .filter(|d| d.get(b"Type").and_then(Object::as_name).ok() == Some(b"Font"))
            })
            .unwrap();
        font.set("ToUnicode", mapping);
        let mut bytes = Vec::new();
        chinese.save_to(&mut bytes).unwrap();
        let result = extract_ephemeral(bytes, "pdf".into(), 1, 1).await.unwrap();
        assert_eq!(result.text.trim(), "中文");
    }

    #[test]
    fn docx_and_txt_logical_pages_round_trip_unicode_and_escape_sequences() {
        let source = "甲\n乙\\\"".repeat(333);
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file("[Content_Types].xml", options).unwrap();
        writer.write_all(br#"<Types><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#).unwrap();
        writer.start_file("word/document.xml", options).unwrap();
        write!(
            writer,
            "<w:document><w:p><w:t>{source}</w:t></w:p></w:document>"
        )
        .unwrap();
        let word = writer.finish().unwrap().into_inner();
        for (ext, bytes, expected) in [
            ("docx", word, format!("{source}\n")),
            ("txt", source.as_bytes().to_vec(), source),
        ] {
            let first = read(&bytes, ext, 1, 1).unwrap();
            assert!(first.has_more);
            assert_eq!((first.total_pages, first.total_chunks), (2, 1));
            let second = read(&bytes, ext, 2, 1).unwrap();
            assert!(!second.has_more);
            assert_eq!(first.text + &second.text, expected);
            assert_eq!(
                error_code(read(&bytes, ext, usize::MAX, 1)),
                "PAGE_OUT_OF_RANGE"
            );
            assert_eq!(error_code(read(&bytes, ext, 1, 2)), "PAGE_OUT_OF_RANGE");
        }
    }

    #[tokio::test]
    async fn scan_blank_malformed_media_and_limits_are_distinct() {
        let scan = pdf_fixture(&[None], 0);
        assert_eq!(
            error_code(extract_ephemeral(scan, "pdf".into(), 1, 1).await),
            "OCR_REQUIRED"
        );
        let malformed = b"%PDF-broken".to_vec();
        assert_eq!(
            error_code(extract_ephemeral(malformed, "pdf".into(), 1, 1).await),
            "TEXT_EXTRACTION_FAILED"
        );
        assert_eq!(
            error_code(extract_ephemeral(b" \n".to_vec(), "txt".into(), 1, 1).await),
            "NO_TEXT_FOUND"
        );
        assert_eq!(
            error_code(extract_ephemeral(vec![0; MAX_BYTES + 1], "pdf".into(), 1, 1).await),
            "FILE_TOO_LARGE"
        );
        assert_eq!(
            error_code(
                extract_ephemeral(
                    pdf_fixture(&[None; MAX_PDF_PAGES + 1], 0),
                    "pdf".into(),
                    1,
                    1
                )
                .await
            ),
            "PAGE_LIMIT_EXCEEDED"
        );
        let mixed = pdf_fixture(&[Some("first page"), None, Some("last page")], 0);
        assert_eq!(
            error_code(extract_ephemeral(mixed.clone(), "pdf".into(), 2, 1).await),
            "OCR_REQUIRED"
        );
        assert_eq!(
            extract_ephemeral(mixed, "pdf".into(), 3, 1)
                .await
                .unwrap()
                .text
                .trim(),
            "last page"
        );
    }

    #[tokio::test]
    async fn blank_pdf_page_returns_no_text_and_cancelled_worker_releases_capacity() {
        let mut pdf = lopdf::Document::load_mem(&pdf_fixture(&[None], 0)).unwrap();
        let page = pdf.get_pages()[&1];
        pdf.change_page_content(page, b"q Q".to_vec()).unwrap();
        let mut blank = Vec::new();
        pdf.save_to(&mut blank).unwrap();
        assert_eq!(
            error_code(extract_ephemeral(blank, "pdf".into(), 1, 1).await),
            "NO_TEXT_FOUND"
        );

        // Poll through worker admission and cancel while its pipes are active.
        // Two cancelled calls would exhaust the per-process worker pool if permits leaked.
        for _ in 0..2 {
            let work = extract_ephemeral(vec![b'x'; MAX_TEXT], "txt".into(), 1, 1);
            tokio::pin!(work);
            tokio::select! {
                biased;
                _ = &mut work => panic!("worker unexpectedly completed synchronously"),
                _ = std::future::ready(()) => {}
            }
        }
        let next = tokio::time::timeout(
            Duration::from_secs(8),
            extract_ephemeral(b"new document".to_vec(), "txt".into(), 1, 1),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(next.text, "new document");
    }

    #[tokio::test]
    async fn twenty_mib_thirty_page_pdf_supports_long_page_continuation() {
        let long = "synthetic ".repeat(130);
        let mut bytes = pdf_fixture(&[Some(long.as_str()); 30], 0);
        let marker = b"startxref";
        let pos = bytes
            .windows(marker.len())
            .rposition(|w| w == marker)
            .unwrap();
        let trailer = bytes.split_off(pos);
        // PDF whitespace before startxref preserves every object and xref offset.
        bytes.resize(MAX_BYTES - trailer.len(), b' ');
        bytes.extend(trailer);
        let first = extract_ephemeral(bytes.clone(), "pdf".into(), 30, 1)
            .await
            .unwrap();
        let last = extract_ephemeral(bytes, "pdf".into(), 30, 2).await.unwrap();
        assert_eq!((first.total_pages, first.total_chunks), (30, 2));
        assert!(first.has_more);
        assert!(!last.has_more);
        assert_eq!((first.text + &last.text).trim(), long.trim());
    }
}
