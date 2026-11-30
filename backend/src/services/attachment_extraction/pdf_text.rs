//! Adapt lopdf's text decoding for explicit Unicode maps and positioned runs.
use super::pdf_metrics::Widths;
use super::{MAX_TEXT, PdfError, PdfResult, PdfTextBudget, bad, pdf_unread as malformed};
use lopdf::{Document, Encoding, Object, ObjectId, content::Content};
use std::collections::BTreeMap;

#[cfg(test)]
pub(super) fn page_text(document: &Document, page: u32, id: ObjectId) -> PdfResult<String> {
    page_text_bounded(document, page, id, &mut PdfTextBudget::default())
}

pub(super) fn page_text_bounded(
    document: &Document,
    page: u32,
    id: ObjectId,
    budget: &mut PdfTextBudget,
) -> PdfResult<String> {
    let content = document
        .get_and_decode_page_content(id)
        .map_err(|_| malformed())?;
    let expanded = super::pdf_forms::expand(document, id, &content)?;
    let originals = if let Some(expanded) = &expanded {
        expanded.fonts.clone()
    } else {
        document
            .get_page_fonts(id)
            .map_err(|_| malformed())?
            .into_iter()
            .map(|(name, font)| (name, font.clone()))
            .collect()
    };
    if expanded.is_none()
        && originals
            .values()
            .all(|font| font.get(b"ToUnicode").is_err())
    {
        let text = document.extract_text(&[page]).map_err(|_| malformed())?;
        budget.charge(text.chars().count())?;
        return Ok(text);
    }
    // Encoding selects glyphs; ToUnicode supplies their actual text. Modify
    // temporary font dictionaries only to select lopdf's explicit map decoder.
    let preferred: BTreeMap<_, _> = originals
        .iter()
        .map(|(name, font)| {
            let mut font = font.clone();
            if font.get(b"ToUnicode").is_ok() {
                font.remove(b"Encoding");
            }
            (name.clone(), font)
        })
        .collect();
    let mut fonts = BTreeMap::new();
    for (name, font) in &preferred {
        let encoding = font.get_font_encoding(document).map_err(|_| malformed())?;
        if font.get(b"ToUnicode").is_ok() && !matches!(encoding, Encoding::UnicodeMapEncoding(_)) {
            return Err(malformed());
        }
        let original = &originals[name];
        let fallback = if standard_fallback(original) {
            Some(
                original
                    .get_font_encoding(document)
                    .map_err(|_| malformed())?,
            )
        } else {
            None
        };
        fonts.insert(
            name.as_slice(),
            Font {
                encoding,
                fallback,
                widths: Widths::load(document, original)?,
            },
        );
    }
    collect(
        document,
        id,
        expanded
            .as_ref()
            .map_or(&content, |expanded| &expanded.content),
        &fonts,
        budget,
    )
}

fn standard_fallback(font: &lopdf::Dictionary) -> bool {
    font.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Type1")
        && matches!(
            font.get(b"BaseFont").and_then(Object::as_name).ok(),
            Some(
                b"Helvetica"
                    | b"Helvetica-Bold"
                    | b"Helvetica-Oblique"
                    | b"Helvetica-BoldOblique"
                    | b"Times-Roman"
                    | b"Times-Bold"
                    | b"Times-Italic"
                    | b"Times-BoldItalic"
                    | b"Courier"
                    | b"Courier-Bold"
                    | b"Courier-Oblique"
                    | b"Courier-BoldOblique"
            )
        )
        && matches!(
            font.get(b"Encoding").and_then(Object::as_name).ok(),
            Some(b"WinAnsiEncoding" | b"StandardEncoding")
        )
}

struct Font<'a> {
    encoding: Encoding<'a>,
    fallback: Option<Encoding<'a>>,
    widths: Widths,
}

#[derive(Default)]
struct Text {
    value: String,
    chars: usize,
}

impl Text {
    fn push(&mut self, value: &str) -> PdfResult<()> {
        self.chars += value.chars().count();
        if self.chars > MAX_TEXT {
            return Err(PdfError::Limit(bad(
                "Document exceeds one million extracted characters.",
            )));
        }
        self.value.push_str(value);
        Ok(())
    }

    fn newline(&mut self) -> PdfResult<()> {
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

type Matrix = [f32; 6];
const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

fn multiply(left: Matrix, right: Matrix) -> Matrix {
    let [a, b, c, d, e, f] = left;
    let [g, h, i, j, k, l] = right;
    [
        a * g + c * h,
        b * g + d * h,
        a * i + c * j,
        b * i + d * j,
        a * k + c * l + e,
        b * k + d * l + f,
    ]
}
fn point(matrix: Matrix, x: f32, y: f32) -> [f32; 2] {
    [
        matrix[0] * x + matrix[2] * y + matrix[4],
        matrix[1] * x + matrix[3] * y + matrix[5],
    ]
}
fn matrix(operands: &[Object]) -> PdfResult<Matrix> {
    if operands.len() != 6 {
        return Err(malformed());
    }
    let mut values = IDENTITY;
    for (index, value) in operands.iter().enumerate() {
        values[index] = number(Some(value))?;
    }
    Ok(values)
}

#[derive(Clone, Copy)]
struct State<'a> {
    font: Option<&'a Font<'a>>,
    size: f32,
    char_space: f32,
    word_space: f32,
    scale: f32,
    leading: f32,
    rise: f32,
    text: Matrix,
    line: Matrix,
    ctm: Matrix,
}
impl Default for State<'_> {
    fn default() -> Self {
        Self {
            font: None,
            size: 0.0,
            char_space: 0.0,
            word_space: 0.0,
            scale: 1.0,
            leading: 0.0,
            rise: 0.0,
            text: IDENTITY,
            line: IDENTITY,
            ctm: IDENTITY,
        }
    }
}
impl State<'_> {
    fn move_line(&mut self, x: f32, y: f32) {
        self.line = multiply(self.line, [1.0, 0.0, 0.0, 1.0, x, y]);
        self.text = self.line;
    }
    fn advance(&mut self, distance: f32) {
        self.text = multiply(self.text, [1.0, 0.0, 0.0, 1.0, distance, 0.0]);
    }
    fn rendered(&self) -> Matrix {
        multiply(self.ctm, self.text)
    }
    fn width(&self, bytes: &[u8]) -> Option<f32> {
        let widths = &self.font?.widths;
        let length = widths.code_bytes?;
        if !bytes.len().is_multiple_of(length) {
            return None;
        }
        let mut advance = 0.0;
        for bytes in bytes.chunks_exact(length) {
            let code = bytes
                .iter()
                .fold(0u32, |code, byte| code * 256 + u32::from(*byte));
            advance += (widths.get(code)? * self.size / 1000.0
                + self.char_space
                + if length == 1 && code == 32 {
                    self.word_space
                } else {
                    0.0
                })
                * self.scale;
        }
        advance.is_finite().then_some(advance)
    }
}

struct Tail {
    end: [f32; 2],
    direction: [f32; 2],
    em: f32,
}

fn cjk(character: char) -> bool {
    matches!(character as u32, 0x2e80..=0x9fff | 0xac00..=0xd7ff | 0xf900..=0xfaff | 0x20000..=0x323af)
}

fn collect(
    document: &Document,
    page: ObjectId,
    content: &Content,
    fonts: &BTreeMap<&[u8], Font<'_>>,
    budget: &mut PdfTextBudget,
) -> PdfResult<String> {
    let mut output = Text::default();
    let mut state = State::default();
    let mut graphics = Vec::new();
    let mut marked: Vec<MarkedText> = Vec::new();
    let mut last_y: Option<f32> = None;
    let mut tail: Option<Tail> = None;
    let mut next_line = false;
    for operation in &content.operations {
        let operands = &operation.operands;
        match operation.operator.as_str() {
            "BT" => {
                state.text = IDENTITY;
                state.line = IDENTITY;
            }
            "q" => graphics.push(state),
            "Q" => state = graphics.pop().ok_or_else(malformed)?,
            "cm" => state.ctm = multiply(state.ctm, matrix(operands)?),
            "Tf" => {
                let name = operands
                    .first()
                    .ok_or_else(malformed)?
                    .as_name()
                    .map_err(|_| malformed())?;
                state.font = Some(fonts.get(name).ok_or_else(malformed)?);
                state.size = number(operands.get(1))?;
            }
            "Tc" => state.char_space = number(operands.first())?,
            "Tw" => state.word_space = number(operands.first())?,
            "Tz" => state.scale = number(operands.first())? / 100.0,
            "TL" => state.leading = number(operands.first())?,
            "Ts" => state.rise = number(operands.first())?,
            "Tm" => {
                state.text = matrix(operands)?;
                state.line = state.text;
            }
            "Td" | "TD" => {
                let x = number(operands.first())?;
                let y = number(operands.get(1))?;
                if operation.operator == "TD" {
                    state.leading = -y;
                }
                state.move_line(x, y);
            }
            "T*" => {
                state.move_line(0.0, -state.leading);
                next_line = true;
            }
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
                if operation.operator == "\"" {
                    state.word_space = number(operands.first())?;
                    state.char_space = number(operands.get(1))?;
                }
                if matches!(operation.operator.as_str(), "'" | "\"") {
                    state.move_line(0.0, -state.leading);
                    next_line = true;
                }
                let operand = operands
                    .get(if operation.operator == "\"" { 2 } else { 0 })
                    .ok_or_else(malformed)?;
                let items = if operation.operator == "TJ" {
                    operand.as_array().map_err(|_| malformed())?.as_slice()
                } else {
                    operand.as_str().map_err(|_| malformed())?;
                    std::slice::from_ref(operand)
                };
                for item in items {
                    if matches!(item, Object::Integer(_) | Object::Real(_)) {
                        let adjustment = number(Some(item))?;
                        state.advance(-adjustment * state.size * state.scale / 1000.0);
                        // Retain the ordinary numeric-gap convention if this
                        // font has no declared advances; never invent widths.
                        if tail.is_none()
                            && adjustment < -100.0
                            && !marked.iter().any(|span| span.replacement.is_some())
                        {
                            budget.charge(1)?;
                            output.push(" ")?;
                        }
                        continue;
                    }
                    let bytes = item.as_str().map_err(|_| malformed())?;
                    let font = state.font.ok_or_else(malformed)?;
                    let mut text = Text::default();
                    let decoded = if let Some(span) =
                        marked.iter_mut().find(|span| span.replacement.is_some())
                    {
                        if !span.emitted {
                            span.emitted = true;
                            text.push(span.replacement.as_deref().unwrap())
                        } else {
                            Ok(())
                        }
                    } else {
                        decode_item_fallback(
                            item,
                            &font.encoding,
                            font.fallback.as_ref(),
                            &mut text,
                        )
                    };
                    // Charge decoded text even if a later glyph makes this
                    // page unread; unread pages cannot reset the global cap.
                    budget.charge(text.chars)?;
                    decoded?;
                    let rendered = state.rendered();
                    let start = point(rendered, 0.0, state.rise);
                    let axis = [rendered[0], rendered[1]];
                    let magnitude = axis[0].hypot(axis[1]);
                    let direction = [axis[0] / magnitude, axis[1] / magnitude];
                    let em = magnitude * (state.size * state.scale).abs();
                    if !text.value.is_empty() {
                        let new_line = next_line
                            || tail.as_ref().map_or_else(
                                || last_y.is_some_and(|previous| (previous - start[1]).abs() > 0.5),
                                |tail| {
                                    let delta = [start[0] - tail.end[0], start[1] - tail.end[1]];
                                    (delta[0] * tail.direction[1] - delta[1] * tail.direction[0])
                                        .abs()
                                        > 0.5
                                        || direction[0] * tail.direction[0]
                                            + direction[1] * tail.direction[1]
                                            < 0.99
                                },
                            );
                        if new_line {
                            if !output.value.is_empty() && !output.value.ends_with('\n') {
                                budget.charge(1)?;
                            }
                            output.newline()?;
                        } else if let Some(tail) = &tail {
                            let delta = [start[0] - tail.end[0], start[1] - tail.end[1]];
                            let gap = delta[0] * tail.direction[0] + delta[1] * tail.direction[1];
                            let cross =
                                (delta[0] * tail.direction[1] - delta[1] * tail.direction[0]).abs();
                            let aligned = direction[0] * tail.direction[0]
                                + direction[1] * tail.direction[1]
                                > 0.99;
                            let edges = output
                                .value
                                .chars()
                                .next_back()
                                .zip(text.value.chars().next());
                            if aligned
                                && cross <= 0.5
                                && gap > 0.20 * em.max(tail.em)
                                && edges.is_some_and(|(left, right)| {
                                    !left.is_whitespace()
                                        && !right.is_whitespace()
                                        && !(cjk(left) && cjk(right))
                                })
                            {
                                budget.charge(1)?;
                                output.push(" ")?;
                            }
                        }
                        output.push(&text.value)?;
                        last_y = Some(start[1]);
                        next_line = false;
                    }
                    tail = if let Some(width) = state.width(bytes) {
                        let end = point(rendered, width, state.rise);
                        state.advance(width);
                        (em.is_finite() && em > 0.0 && end.iter().all(|v| v.is_finite()))
                            .then_some(Tail { end, direction, em })
                    } else {
                        None
                    };
                }
            }
            _ => {}
        }
    }
    if !marked.is_empty() || !graphics.is_empty() {
        return Err(malformed());
    }
    if !output.value.is_empty() && !output.value.ends_with('\n') {
        budget.charge(1)?;
    }
    output.newline()?;
    Ok(output.value)
}

fn marked_replacement(
    document: &Document,
    page: ObjectId,
    operand: &Object,
) -> PdfResult<Option<String>> {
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

fn number(value: Option<&Object>) -> PdfResult<f32> {
    let number = value
        .ok_or_else(malformed)?
        .as_float()
        .map_err(|_| malformed())?;
    if !number.is_finite() {
        return Err(malformed());
    }
    Ok(number)
}

fn actual_text(value: &Object) -> PdfResult<String> {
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

#[cfg(test)]
fn decode_item(operand: &Object, encoding: &Encoding<'_>, output: &mut Text) -> PdfResult<()> {
    decode_item_fallback(operand, encoding, None, output)
}

fn decode_item_fallback(
    operand: &Object,
    encoding: &Encoding<'_>,
    fallback: Option<&Encoding<'_>>,
    output: &mut Text,
) -> PdfResult<()> {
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
                    let (length, value) = if let Some(found) = found {
                        found
                    } else if let Some(fallback) = fallback {
                        let text = Document::decode_text(fallback, &remaining[..1])
                            .map_err(|_| malformed())?;
                        if text.chars().count() != 1 || text.contains('\u{fffd}') {
                            return Err(malformed());
                        }
                        output.push(&text)?;
                        remaining = &remaining[1..];
                        continue;
                    } else {
                        return Err(malformed());
                    };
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

    // Standard PDF dictionaries and generated CMaps only: no platform font files.
    fn mapped_fixture(
        contents: &[&[u8]],
        cid: bool,
        standard: Option<&str>,
        partial: bool,
    ) -> Document {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let mut entries = if partial {
            vec![(65, 'A')]
        } else {
            (32u32..=126)
                .map(|code| (code, char::from_u32(code).unwrap()))
                .collect::<Vec<_>>()
        };
        if cid {
            entries.extend([(256, '中'), (257, '文')]);
        }
        let mut mapping = format!(
            "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Synthetic def /CMapType 2 def\n1 begincodespacerange\n{}\nendcodespacerange\n{} beginbfchar\n",
            if cid { "<0000> <FFFF>" } else { "<00> <FF>" },
            entries.len()
        );
        for (code, character) in entries {
            mapping.push_str(&format!(
                "<{code:0width$X}> <{:04X}>\n",
                character as u32,
                width = if cid { 4 } else { 2 }
            ));
        }
        mapping.push_str("endbfchar endcmap CMapName currentdict /CMap defineresource pop end end");
        let unicode = document.add_object(Stream::new(dictionary! {}, mapping.into_bytes()));
        let font = if cid {
            let descendant = document.add_object(dictionary! {
                "Type"=>"Font", "Subtype"=>"CIDFontType2", "BaseFont"=>"SyntheticCID",
                "CIDSystemInfo"=>dictionary! {"Registry"=>Object::string_literal("Adobe"),"Ordering"=>Object::string_literal("Identity"),"Supplement"=>0},
                "DW"=>500, "W"=>vec![69.into(),Object::Array(vec![500.into()]),256.into(),257.into(),1000.into()],
            });
            dictionary! {"Type"=>"Font","Subtype"=>"Type0","BaseFont"=>"SyntheticCID","Encoding"=>"Identity-H",
            "DescendantFonts"=>vec![descendant.into()],"ToUnicode"=>unicode}
        } else {
            dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>if standard.is_some() {"Helvetica"} else {"SyntheticSubset"},
            "Encoding"=>standard.unwrap_or("WinAnsiEncoding"),"FirstChar"=>32,"Widths"=>vec![Object::Integer(500);95],"ToUnicode"=>unicode}
        };
        let font = document.add_object(font);
        let mut kids = Vec::new();
        for content in contents {
            let content = document.add_object(Stream::new(dictionary! {}, content.to_vec()));
            let page = document.add_object(dictionary! {"Type"=>"Page","Parent"=>pages,
            "MediaBox"=>vec![0.into(),0.into(),600.into(),800.into()],"Contents"=>content,
            "Resources"=>dictionary! {"Font"=>dictionary! {"F"=>font}}});
            kids.push(page.into());
        }
        document.objects.insert(
            pages,
            Object::Dictionary(
                dictionary! {"Type"=>"Pages","Count"=>kids.len() as i64,"Kids"=>kids},
            ),
        );
        let catalog = document.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages});
        document.trailer.set("Root", catalog);
        document
    }

    async fn assert_both_workers(mut document: Document, expected: &str) {
        let bytes = bytes(&mut document);
        let shared = super::super::extract(bytes.clone(), "pdf".into())
            .await
            .unwrap();
        assert_eq!(shared.text, expected);
        let slice = super::super::extract_ephemeral(bytes, "pdf".into(), 1, 1)
            .await
            .unwrap();
        assert_eq!(slice.text, expected);
        assert_eq!((slice.page, slice.total_pages), (1, 1));
    }

    #[tokio::test]
    async fn strict_content_failures_are_confined_to_the_affected_physical_page_in_both_workers() {
        for bad_page in [
            b"BT /F 12 Tf (do not leak this prefix) Tj <FF> Tj ET".as_slice(),
            b"BT /F 12 Tf (do not leak this prefix) Tj ET Q",
            b"BT /F 12 Tf (do not leak this prefix) Tj ET EMC",
            b"BT /F 12 Tf (do not leak this prefix) Tj ET /Span << /ActualText (unterminated) >> BDC",
        ] {
            let mut document = mapped_fixture(&[
                b"BT /F 12 Tf 1 0 0 1 30 760 Tm (First project) Tj ET",
                b"BT /F 12 Tf 1 0 0 1 30 760 Tm (Second project) Tj ET", bad_page,
            ], false, None, false);
            let bytes = bytes(&mut document);
            let shared = super::super::extract(bytes.clone(), "pdf".into()).await.unwrap();
            assert_eq!(shared.text, "First project\n\nSecond project\n\n\n");
            let coverage = shared.pdf.as_ref().unwrap();
            assert_eq!(coverage.classification, "mixed");
            assert_eq!(coverage.text_pages, [1,2]);
            assert_eq!(coverage.unread_pages, [3]);
            assert_eq!(shared.sections.len(), 3);
            assert_eq!(shared.sections[2].offset, "First project\n\nSecond project\n\n".chars().count());
            for (page, expected) in [(1,"First project\n\n"),(2,"Second project\n\n")] {
                let read = super::super::extract_ephemeral(bytes.clone(), "pdf".into(), page, 1).await.unwrap();
                assert_eq!(read.text, expected);
                assert_eq!(read.total_pages, 3);
            }
            assert!(matches!(super::super::extract_ephemeral(bytes, "pdf".into(), 3, 1).await,
                Err(crate::errors::AppError::BadRequest(code)) if code == "TEXT_EXTRACTION_FAILED"));
        }
    }

    #[tokio::test]
    async fn partial_unicode_maps_use_only_declared_standard_font_fallback_in_both_workers() {
        for (encoding, content, expected) in [
            (
                "WinAnsiEncoding",
                b"BT /F 12 Tf (AB caf\xe9 \x80) Tj ET".as_slice(),
                "AB café €\n\n",
            ),
            (
                "StandardEncoding",
                b"BT /F 12 Tf (AB words) Tj ET",
                "AB words\n\n",
            ),
        ] {
            assert_both_workers(
                mapped_fixture(&[content], false, Some(encoding), true),
                expected,
            )
            .await;
            // Identical bytes in a custom font cannot borrow the standard map.
            let mut custom = mapped_fixture(&[content], false, None, true);
            let page = custom.get_pages()[&1];
            assert!(matches!(page_text(&custom, 1, page), Err(PdfError::Unread)));
            let font_id = custom.get_page_fonts(page).unwrap()[b"F".as_slice()]
                .get(b"ToUnicode")
                .unwrap()
                .clone();
            let custom_font = custom.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica",
                "Encoding"=>dictionary! {"BaseEncoding"=>encoding,"Differences"=>vec![66.into(),Object::Name(b"gid1".to_vec())]},"ToUnicode"=>font_id});
            custom
                .get_object_mut(page)
                .unwrap()
                .as_dict_mut()
                .unwrap()
                .set(
                    "Resources",
                    dictionary! {"Font"=>dictionary! {"F"=>custom_font}},
                );
            assert!(matches!(page_text(&custom, 1, page), Err(PdfError::Unread)));
        }
    }

    #[tokio::test]
    async fn later_page_text_limits_fail_the_whole_document_even_after_an_unread_page() {
        let huge = format!("BT /F 12 Tf ({}) Tj ET", "A".repeat(MAX_TEXT));
        let mut document = mapped_fixture(
            &[b"BT /F 12 Tf (First) Tj ET", b"Q", huge.as_bytes()],
            false,
            None,
            false,
        );
        let serialized = bytes(&mut document);
        assert!(
            matches!(super::super::extract(serialized.clone(), "pdf".into()).await,
            Err(crate::errors::AppError::BadRequest(reason)) if reason == "Document exceeds one million extracted characters.")
        );
        for page in [1, 2, 3] {
            assert!(
                matches!(super::super::extract_ephemeral(serialized.clone(), "pdf".into(), page, 1).await,
                Err(crate::errors::AppError::BadRequest(reason)) if reason == "TEXT_LIMIT_EXCEEDED")
            );
        }
        // Decoded text on a page that later becomes unread still consumes the cap.
        let discarded = format!("BT /F 12 Tf ({}) Tj <FF> Tj ET", "A".repeat(MAX_TEXT / 2));
        let second = format!("BT /F 12 Tf ({}) Tj ET", "A".repeat(MAX_TEXT / 2 + 1));
        let mut document = mapped_fixture(
            &[discarded.as_bytes(), second.as_bytes()],
            false,
            None,
            false,
        );
        let budget = &mut PdfTextBudget::default();
        assert!(matches!(
            page_text_bounded(&document, 1, document.get_pages()[&1], budget),
            Err(PdfError::Unread)
        ));
        assert_eq!(budget.0, MAX_TEXT / 2);
        // Exercise the worker boundary as well as the precise internal counter.
        assert!(
            matches!(super::super::extract_ephemeral(bytes(&mut document), "pdf".into(), 1, 1).await,
            Err(crate::errors::AppError::BadRequest(reason)) if reason == "TEXT_LIMIT_EXCEEDED")
        );
    }

    #[tokio::test]
    async fn declared_advances_distinguish_word_gaps_from_contiguous_glyphs_and_cjk_in_both_workers()
     {
        for cid in [false, true] {
            let encode = |text: &str| -> String {
                text.chars()
                    .map(|character| {
                        if cid {
                            format!("{:04X}", character as u32)
                        } else {
                            format!("{:02X}", character as u32)
                        }
                    })
                    .collect()
            };
            let content = format!(
                "BT /F 10 Tf 1 0 0 1 30 760 Tm <{}> Tj ET BT /F 10 Tf 1 0 0 1 70 760 Tm <{}> Tj ET\n\
                 BT /F 10 Tf 1 0 0 1 30 730 Tm <{}> Tj ET BT /F 10 Tf 1 0 0 1 35 730 Tm <{}> Tj ET\n\
                 BT /F 10 Tf 2 Tc 50 Tz 1 0 0 1 30 700 Tm <{}> Tj ET BT /F 10 Tf 1 0 0 1 33.5 700 Tm <{}> Tj ET\n\
                 BT /F 10 Tf 0 Tc 100 Tz 1 0 0 1 30 670 Tm [<{}> -600 <{}>] TJ ET\n\
                 BT /F 10 Tf 1 0 0 1 30 640 Tm [<{}> 50 <{}>] TJ ET\n\
                 q 2 0 0 2 0 0 cm BT /F 10 Tf 1 0 0 1 15 300 Tm <{}> Tj ET BT /F 10 Tf 1 0 0 1 35 300 Tm <{}> Tj ET Q\n\
                 BT /F 10 Tf 0 1 -1 0 200 600 Tm <{}> Tj ET BT /F 10 Tf 0 1 -1 0 200 620 Tm <{}> Tj ET\n\
                 BT /F 10 Tf 1 0 0 1 30 570 Tm 4 Tw <{}> Tj ET BT /F 10 Tf 1 0 0 1 {} 570 Tm <{}> Tj ET",
                encode("Quality"),
                encode("Engineer"),
                encode("A"),
                encode("B"),
                encode("A"),
                encode("B"),
                encode("Quality"),
                encode("Engineer"),
                encode("A"),
                encode("B"),
                encode("Gap"),
                encode("Word"),
                encode("Gap"),
                encode("Word"),
                encode("A B"),
                if cid { 45 } else { 49 },
                encode("C")
            );
            assert_both_workers(
                mapped_fixture(&[content.as_bytes()], cid, None, false),
                "Quality Engineer\nAB\nAB\nQuality Engineer\nAB\nGap Word\nGap Word\nA BC\n\n",
            )
            .await;
        }
        // A visible but small extra gap does not turn CJK into separate words.
        assert_both_workers(mapped_fixture(&[b"BT /F 10 Tf 1 0 0 1 30 760 Tm <0100> Tj ET BT /F 10 Tf 1 0 0 1 43 760 Tm <0101> Tj ET"], true, None, false), "中文\n\n").await;
    }

    #[tokio::test]
    async fn malformed_active_or_unused_widths_preserve_decoded_text_in_both_workers() {
        for cid in [false, true] {
            for unused in [false, true] {
                let encode = |text: &str| -> String {
                    text.chars()
                        .map(|character| {
                            format!(
                                "{:0width$X}",
                                character as u32,
                                width = if cid { 4 } else { 2 }
                            )
                        })
                        .collect()
                };
                let content = format!(
                    "BT /Good 10 Tf 1 0 0 1 30 760 Tm <{}> Tj ET BT /Good 10 Tf 1 0 0 1 70 760 Tm <{}> Tj ET \
                     BT /{active} 10 Tf 1 0 0 1 30 730 Tm <{}> Tj ET \
                     BT /{active} 10 Tf 1 0 0 1 30 700 Tm <{}> Tj ET BT /{active} 10 Tf 1 0 0 1 100 700 Tm <{}> Tj ET",
                    encode("Quality"),
                    encode("Engineer"),
                    encode("Proofread"),
                    encode("AB"),
                    encode("CD"),
                    active = if unused { "Good" } else { "F" }
                );
                let mut document = mapped_fixture(&[content.as_bytes()], cid, None, false);
                let page = document.get_pages()[&1];
                let good = document.get_page_fonts(page).unwrap()[b"F".as_slice()].clone();
                let mut bad = good.clone();
                if cid {
                    let descendants = good.get(b"DescendantFonts").unwrap().as_array().unwrap();
                    let mut descendant = document
                        .dereference(&descendants[0])
                        .unwrap()
                        .1
                        .as_dict()
                        .unwrap()
                        .clone();
                    descendant.set(
                        "W",
                        vec![
                            65.into(),
                            70.into(),
                            500.into(),
                            68.into(),
                            72.into(),
                            600.into(),
                        ],
                    );
                    let descendant = document.add_object(descendant);
                    bad.set("DescendantFonts", vec![Object::Reference(descendant)]);
                } else {
                    bad.remove(b"FirstChar");
                }
                let unknown = Widths::load(&document, &bad).unwrap();
                assert_eq!(unknown.code_bytes, None);
                assert_eq!(
                    unknown.get(65),
                    None,
                    "invalid ranges must not retain a partial/default width"
                );
                let good = document.add_object(good);
                let bad = document.add_object(bad);
                document
                    .get_object_mut(page)
                    .unwrap()
                    .as_dict_mut()
                    .unwrap()
                    .set(
                        "Resources",
                        dictionary! {"Font"=>dictionary! {"F"=>bad,"Good"=>good}},
                    );
                assert_both_workers(
                    document,
                    if unused {
                        "Quality Engineer\nProofread\nAB CD\n\n"
                    } else {
                        "Quality Engineer\nProofread\nABCD\n\n"
                    },
                )
                .await;
            }
        }
    }

    #[tokio::test]
    async fn actual_text_suppresses_tj_fallback_separators_without_declared_widths_in_both_workers()
    {
        let mut document = mapped_fixture(&[b"/Span << /ActualText (Proof) >> BDC BT /F 12 Tf 1 0 0 1 30 760 Tm [(AA) -250 (AA)] TJ EMC (read) Tj ET"],false,None,false);
        let page = document.get_pages()[&1];
        let font = document.get_page_fonts(page).unwrap()[b"F".as_slice()].clone();
        let mut font = font;
        font.remove(b"Widths");
        let font = document.add_object(font);
        document
            .get_object_mut(page)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Resources", dictionary! {"Font"=>dictionary! {"F"=>font}});
        assert_both_workers(document, "Proofread\n\n").await;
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
