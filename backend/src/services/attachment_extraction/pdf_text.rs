//! Adapt lopdf's text decoding for explicit Unicode maps and positioned runs.
use super::{AppResult, MAX_TEXT, bad, malformed};
use lopdf::{Document, Encoding, Object, ObjectId, content::Content};
use std::collections::BTreeMap;

pub(super) fn page_text(document: &Document, page: u32, id: ObjectId) -> AppResult<String> {
    let content = document
        .get_and_decode_page_content(id)
        .map_err(|_| malformed())?;
    let expanded = super::pdf_forms::expand(document, id, &content)?;
    let fonts = if let Some(expanded) = &expanded {
        expanded.fonts.clone()
    } else {
        document
            .get_page_fonts(id)
            .map_err(|_| malformed())?
            .into_iter()
            .map(|(name, font)| (name, font.clone()))
            .collect()
    };
    if expanded.is_none() && fonts.values().all(|font| font.get(b"ToUnicode").is_err()) {
        return document.extract_text(&[page]).map_err(|_| malformed());
    }
    // A ToUnicode map describes extraction, while Encoding describes glyph
    // selection. Removing Encoding only from these temporary dictionaries
    // makes lopdf parse the explicit map instead of guessing from glyph names.
    let fonts: BTreeMap<_, _> = fonts
        .into_iter()
        .map(|(name, font)| {
            let mut font = font.clone();
            if font.get(b"ToUnicode").is_ok() {
                font.remove(b"Encoding");
            }
            (name, font)
        })
        .collect();
    let mut encodings = BTreeMap::new();
    for (name, font) in &fonts {
        let encoding = font.get_font_encoding(document).map_err(|_| malformed())?;
        if font.get(b"ToUnicode").is_ok() && !matches!(encoding, Encoding::UnicodeMapEncoding(_)) {
            // lopdf falls back to StandardEncoding after a malformed map.
            return Err(malformed());
        }
        encodings.insert(name.as_slice(), encoding);
    }
    collect(
        document,
        id,
        expanded
            .as_ref()
            .map_or(&content, |expanded| &expanded.content),
        &encodings,
    )
}

#[derive(Default)]
struct Text {
    value: String,
    chars: usize,
}

impl Text {
    fn push(&mut self, value: &str) -> AppResult<()> {
        self.chars += value.chars().count();
        if self.chars > MAX_TEXT {
            return Err(bad("Document exceeds one million extracted characters."));
        }
        self.value.push_str(value);
        Ok(())
    }

    fn newline(&mut self) -> AppResult<()> {
        if !self.value.is_empty() && !self.value.ends_with('\n') {
            self.push("\n")?;
        }
        Ok(())
    }
}

struct MarkedText {
    replacement: Option<String>,
    emitted: bool,
}

fn collect(
    document: &Document,
    page: ObjectId,
    content: &Content,
    encodings: &BTreeMap<&[u8], Encoding<'_>>,
) -> AppResult<String> {
    let mut output = Text::default();
    let mut current = None;
    let mut marked: Vec<MarkedText> = Vec::new();
    let mut position = [0.0, 0.0];
    let mut transform = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut graphics = Vec::new();
    let mut last_y: Option<f32> = None;
    let mut next_line = false;
    for operation in &content.operations {
        let operands = &operation.operands;
        match operation.operator.as_str() {
            "BT" => position = [0.0, 0.0],
            "q" => graphics.push((current, position, transform)),
            "Q" => {
                (current, position, transform) = graphics.pop().ok_or_else(malformed)?;
            }
            "cm" => {
                let matrix = (0..6)
                    .map(|index| number(operands.get(index)))
                    .collect::<AppResult<Vec<_>>>()?;
                let [a, b, c, d, e, f] = transform;
                transform = [
                    a * matrix[0] + c * matrix[1],
                    b * matrix[0] + d * matrix[1],
                    a * matrix[2] + c * matrix[3],
                    b * matrix[2] + d * matrix[3],
                    a * matrix[4] + c * matrix[5] + e,
                    b * matrix[4] + d * matrix[5] + f,
                ];
            }
            "Tf" => {
                let name = operands
                    .first()
                    .ok_or_else(malformed)?
                    .as_name()
                    .map_err(|_| malformed())?;
                current = Some(encodings.get(name).ok_or_else(malformed)?);
            }
            "Tm" => position = [number(operands.get(4))?, number(operands.get(5))?],
            "Td" | "TD" => {
                position[0] += number(operands.first())?;
                position[1] += number(operands.get(1))?;
            }
            "T*" => next_line = true,
            "BMC" | "BDC" => {
                let replacement = if operation.operator == "BDC" {
                    marked_replacement(document, page, operands.get(1).ok_or_else(malformed)?)?
                } else {
                    None
                };
                marked.push(MarkedText {
                    replacement,
                    emitted: false,
                });
            }
            "EMC" => {
                marked.pop().ok_or_else(malformed)?;
            }
            "Tj" | "TJ" | "'" | "\"" => {
                if matches!(operation.operator.as_str(), "'" | "\"") {
                    next_line = true;
                }
                let mut text = Text::default();
                if let Some(span) = marked.iter_mut().find(|span| span.replacement.is_some()) {
                    if !span.emitted {
                        text.push(span.replacement.as_deref().unwrap())?;
                        span.emitted = true;
                    }
                } else {
                    let operand = operands
                        .get(if operation.operator == "\"" { 2 } else { 0 })
                        .ok_or_else(malformed)?;
                    let encoding = current.ok_or_else(malformed)?;
                    if operation.operator == "TJ" {
                        for item in operand.as_array().map_err(|_| malformed())? {
                            decode_item(item, encoding, &mut text)?;
                        }
                    } else {
                        operand.as_str().map_err(|_| malformed())?;
                        decode_item(operand, encoding, &mut text)?;
                    }
                }
                if !text.value.is_empty() {
                    let y = transform[1] * position[0] + transform[3] * position[1] + transform[5];
                    // ET ends a text object, which may contain only one glyph.
                    // Positioned runs at the same baseline belong to one line.
                    if next_line || last_y.is_some_and(|previous| (previous - y).abs() > 0.5) {
                        output.newline()?;
                    }
                    output.push(&text.value)?;
                    last_y = Some(y);
                    next_line = false;
                }
            }
            _ => {}
        }
    }
    if !marked.is_empty() {
        return Err(malformed());
    }
    output.newline()?;
    Ok(output.value)
}

fn marked_replacement(
    document: &Document,
    page: ObjectId,
    operand: &Object,
) -> AppResult<Option<String>> {
    let (_, value) = document.dereference(operand).map_err(|_| malformed())?;
    let properties = if let Object::Name(name) = value {
        let (direct, ids) = document.get_page_resources(page).map_err(|_| malformed())?;
        let mut found = None;
        for resources in direct.into_iter().chain(
            ids.iter()
                .filter_map(|id| document.get_dictionary(*id).ok()),
        ) {
            if let Ok(properties) = resources.get(b"Properties") {
                let (_, properties) = document.dereference(properties).map_err(|_| malformed())?;
                let properties = properties.as_dict().map_err(|_| malformed())?;
                if let Ok(value) = properties.get(name) {
                    found = Some(document.dereference(value).map_err(|_| malformed())?.1);
                    break;
                }
            }
        }
        found
            .ok_or_else(malformed)?
            .as_dict()
            .map_err(|_| malformed())?
    } else {
        value.as_dict().map_err(|_| malformed())?
    };
    properties
        .get(b"ActualText")
        .ok()
        .map(|value| actual_text(document.dereference(value).map_err(|_| malformed())?.1))
        .transpose()
}

fn number(value: Option<&Object>) -> AppResult<f32> {
    value
        .ok_or_else(malformed)?
        .as_float()
        .map_err(|_| malformed())
}

fn actual_text(value: &Object) -> AppResult<String> {
    let bytes = value.as_str().map_err(|_| malformed())?;
    if bytes.starts_with(b"\xfe\xff") && bytes.len() % 2 != 0 {
        return Err(malformed());
    }
    if let Some(bytes) = bytes.strip_prefix(b"\xef\xbb\xbf") {
        return std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| malformed());
    }
    lopdf::decode_text_string(value).map_err(|_| malformed())
}

fn decode_item(operand: &Object, encoding: &Encoding<'_>, output: &mut Text) -> AppResult<()> {
    match operand {
        Object::String(bytes, _) => {
            if let Encoding::UnicodeMapEncoding(map) = encoding {
                let mut remaining = bytes.as_slice();
                while !remaining.is_empty() {
                    let mut code = 0u32;
                    let mut found = None;
                    for (index, byte) in remaining.iter().take(4).enumerate() {
                        code = (code << 8) | u32::from(*byte);
                        if let Some(value) = map.get(code, (index + 1) as u8) {
                            found = Some((index + 1, value));
                            break;
                        }
                    }
                    let (length, value) = found.ok_or_else(malformed)?;
                    // Decode each mapped sequence into the bounded output.
                    // Surrogate pairs count as one Unicode character.
                    for character in char::decode_utf16(value) {
                        let character = character.map_err(|_| malformed())?;
                        output.push(character.encode_utf8(&mut [0; 4]))?;
                    }
                    remaining = &remaining[length..];
                }
            } else {
                let text = Document::decode_text(encoding, bytes).map_err(|_| malformed())?;
                output.push(&text)?;
            }
        }
        Object::Integer(_) | Object::Real(_) if number(Some(operand))? < -100.0 => {
            output.push(" ")?;
        }
        Object::Integer(_) | Object::Real(_) => {}
        _ => return Err(malformed()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{Stream, content::Operation, dictionary};

    const LINES: [&str; 6] = [
        "Project Atlas",
        "Built a synthetic search index.",
        "项目经验",
        "负责数据验证",
        "技术栈与职责",
        "Rust 🦀",
    ];

    // A durable reproduction of custom glyph names plus ToUnicode, with no
    // platform font binary. Every glyph is a separate positioned text object;
    // TJ arrays and ActualText exercise the forms used by real PDF exporters.
    fn fixture() -> Document {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let characters: std::collections::BTreeSet<_> = LINES.join("").chars().collect();
        let codes: BTreeMap<_, _> = characters
            .into_iter()
            .enumerate()
            .map(|(index, character)| (character, 33 + index as u8))
            .collect();
        let mut mapping = String::from(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Synthetic def\n/CMapType 2 def\n1 begincodespacerange\n<00> <FF>\nendcodespacerange\n",
        );
        mapping.push_str(&format!("{} beginbfchar\n", codes.len()));
        for (character, code) in &codes {
            let mapped = if *character == '目' {
                '\u{2f6c}'
            } else {
                *character
            };
            let destination: String = mapped
                .to_string()
                .encode_utf16()
                .map(|unit| format!("{unit:04X}"))
                .collect();
            mapping.push_str(&format!("<{code:02X}> <{destination}>\n"));
        }
        mapping.push_str(
            "endbfchar\nendcmap\nCMapName currentdict /CMap defineresource pop\nend\nend",
        );
        let unicode = document.add_object(Stream::new(dictionary! {}, mapping.into_bytes()));
        let mut differences = vec![Object::Integer(33)];
        differences
            .extend((0..codes.len()).map(|index| Object::Name(format!("gid{index}").into_bytes())));
        let font = document.add_object(dictionary! {
            "Type"=>"Font", "Subtype"=>"Type1", "BaseFont"=>"SyntheticSubset",
            "Encoding"=>dictionary! {"Type"=>"Encoding", "Differences"=>differences},
            "ToUnicode"=>unicode,
        });
        let mut operations = Vec::new();
        for (line, text) in LINES.iter().enumerate() {
            for (column, character) in text.chars().enumerate() {
                if character == '目' {
                    operations.push(Operation::new(
                        "BDC",
                        vec![
                            Object::Name(b"Span".to_vec()),
                            Object::Dictionary(
                                dictionary! {"ActualText"=>lopdf::text_string("目")},
                            ),
                        ],
                    ));
                }
                operations.extend([
                    Operation::new("BT", vec![]),
                    Operation::new(
                        "Tm",
                        vec![
                            1.into(),
                            0.into(),
                            0.into(),
                            1.into(),
                            (42 + column as i64 * 16).into(),
                            (760 - line as i64 * 33).into(),
                        ],
                    ),
                    Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 16.into()]),
                    Operation::new(
                        "TJ",
                        vec![Object::Array(vec![
                            Object::string_literal(vec![codes[&character]]),
                            Object::Real(0.3),
                        ])],
                    ),
                    Operation::new("ET", vec![]),
                ]);
                if character == '目' {
                    operations.push(Operation::new("EMC", vec![]));
                }
            }
        }
        let content = document.add_object(Stream::new(
            dictionary! {},
            Content { operations }.encode().unwrap(),
        ));
        let page = document.add_object(dictionary! {
            "Type"=>"Page", "Parent"=>pages, "MediaBox"=>vec![0.into(),0.into(),595.into(),842.into()],
            "Contents"=>content, "Resources"=>dictionary! {"Font"=>dictionary! {"F1"=>font}},
        });
        document.objects.insert(
            pages,
            Object::Dictionary(
                dictionary! {"Type"=>"Pages", "Kids"=>vec![page.into()], "Count"=>1},
            ),
        );
        let catalog = document.add_object(dictionary! {"Type"=>"Catalog", "Pages"=>pages});
        document.trailer.set("Root", catalog);
        document
    }

    fn bytes(document: &mut Document) -> Vec<u8> {
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    fn replace_content(document: &mut Document, content: &[u8]) -> ObjectId {
        let page = document.get_pages()[&1];
        document
            .change_page_content(page, content.to_vec())
            .unwrap();
        page
    }

    #[tokio::test]
    async fn custom_encoding_unicode_actual_text_and_positioned_lines_survive_both_workers() {
        let mut document = fixture();
        let bytes = bytes(&mut document);
        let expected = format!("{}\n\n", LINES.join("\n"));
        let shared = super::super::extract(bytes.clone(), "pdf".into())
            .await
            .unwrap();
        assert_eq!(shared.text, expected);
        assert_eq!(shared.sections.len(), 1);
        assert_eq!(shared.pdf.as_ref().unwrap().text_pages, [1]);
        let slice = super::super::extract_ephemeral(bytes, "pdf".into(), 1, 1)
            .await
            .unwrap();
        assert_eq!(slice.text, expected);
        assert_eq!(
            (slice.page, slice.total_pages, slice.total_chunks),
            (1, 1, 1)
        );
        assert!(!slice.has_more);
    }

    #[test]
    fn named_actual_text_resolves_resources_and_malformed_spans_or_arrays_fail() {
        let mut document = fixture();
        let page = replace_content(
            &mut document,
            b"/Span /Replacement BDC BT /F1 16 Tf 1 0 0 1 42 760 Tm (!) Tj ET EMC",
        );
        let replacement =
            document.add_object(dictionary! {"ActualText"=>lopdf::text_string("项目经验")});
        document
            .get_object_mut(page)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .get_mut(b"Resources")
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Properties", dictionary! {"Replacement"=>replacement});
        assert_eq!(page_text(&document, 1, page).unwrap(), "项目经验\n");
        document
            .get_object_mut(replacement)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("ActualText", Object::Integer(7));
        assert!(page_text(&document, 1, page).is_err());
        for content in [
            b"/Span /Missing BDC BT /F1 16 Tf (!) Tj ET EMC".as_slice(),
            b"/Span << /ActualText (x) >> BDC BT /F1 16 Tf (!) Tj ET",
            b"EMC BT /F1 16 Tf (!) Tj ET",
            b"BT /F1 16 Tf [[(!)]] TJ ET",
        ] {
            replace_content(&mut document, content);
            assert!(page_text(&document, 1, page).is_err());
        }
    }

    #[test]
    fn missing_or_invalid_unicode_map_never_becomes_guessed_success() {
        let mut document = fixture();
        let page = replace_content(&mut document, b"BT /F1 16 Tf <FF> Tj ET");
        assert!(page_text(&document, 1, page).is_err());
        let unicode = document.get_page_fonts(page).unwrap()[b"F1".as_slice()]
            .get(b"ToUnicode")
            .unwrap()
            .as_reference()
            .unwrap();
        let stream = document
            .get_object_mut(unicode)
            .unwrap()
            .as_stream_mut()
            .unwrap();
        stream.set_plain_content(b"invalid cmap".to_vec());
        assert!(page_text(&document, 1, page).is_err());
    }

    #[test]
    fn mapped_sequences_stop_at_character_limit_and_count_surrogate_pairs_once() {
        let document = fixture();
        let page = document.get_pages()[&1];
        let mut font = document.get_page_fonts(page).unwrap()[b"F1".as_slice()].clone();
        font.remove(b"Encoding");
        let encoding = font.get_font_encoding(&document).unwrap();
        let crab_code = if let Encoding::UnicodeMapEncoding(map) = &encoding {
            (33..=255)
                .find(|code| map.get(*code, 1).as_deref() == Some(&[0xd83e, 0xdd80]))
                .unwrap() as u8
        } else {
            panic!("expected Unicode mapping");
        };
        let mut output = Text {
            value: String::new(),
            chars: MAX_TEXT - 1,
        };
        decode_item(
            &Object::string_literal(vec![crab_code]),
            &encoding,
            &mut output,
        )
        .unwrap();
        assert_eq!(output.value, "🦀");
        assert_eq!(output.chars, MAX_TEXT);
        let error = decode_item(
            &Object::string_literal(vec![crab_code; 100_000]),
            &encoding,
            &mut output,
        )
        .unwrap_err();
        assert!(error.to_string().contains("one million"));
        assert_eq!(output.value, "🦀");
    }

    #[test]
    fn pages_without_unicode_maps_keep_lopdf_text_behavior() {
        let mut document = fixture();
        let page = document.get_pages()[&1];
        let font = document
            .get_dictionary(page)
            .unwrap()
            .get(b"Resources")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"Font")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"F1")
            .unwrap()
            .as_reference()
            .unwrap();
        let font = document
            .get_object_mut(font)
            .unwrap()
            .as_dict_mut()
            .unwrap();
        font.remove(b"ToUnicode");
        font.set("Encoding", "WinAnsiEncoding");
        replace_content(
            &mut document,
            b"BT /F1 16 Tf [(ordinary) -150 (text)] TJ T* (second line) Tj ET",
        );
        assert_eq!(
            page_text(&document, 1, page).unwrap(),
            document.extract_text(&[1]).unwrap()
        );
    }
}
