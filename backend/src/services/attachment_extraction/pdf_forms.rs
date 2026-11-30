//! Expand invoked Form XObjects in drawing order with bounded work/resources.
use super::{AppResult, malformed};
use lopdf::{
    Dictionary, Document, Object, ObjectId, Stream,
    content::{Content, Operation},
};
use std::{
    collections::{BTreeMap, HashSet},
    io::Read,
};

const MAX_DEPTH: usize = 32;
const MAX_INVOCATIONS: usize = 1000;
const MAX_EXPANDED: usize = 40 * 1024 * 1024;
const MAX_OPERATIONS: usize = 1_000_000;

pub(super) struct Expanded {
    pub content: Content,
    pub fonts: BTreeMap<Vec<u8>, Dictionary>,
}

#[derive(Clone)]
struct Resources<'a> {
    owner: ObjectId,
    dictionaries: Vec<&'a Dictionary>,
}

fn resource<'a>(
    document: &'a Document,
    resources: &Resources<'a>,
    category: &[u8],
    name: &[u8],
) -> AppResult<&'a Object> {
    for dictionary in &resources.dictionaries {
        if let Ok(category) = dictionary.get(category) {
            let (_, category) = document.dereference(category).map_err(|_| malformed())?;
            if let Ok(value) = category.as_dict().map_err(|_| malformed())?.get(name) {
                return Ok(value);
            }
        }
    }
    Err(malformed())
}

pub(super) fn expand(
    document: &Document,
    page: ObjectId,
    content: &Content,
) -> AppResult<Option<Expanded>> {
    let (direct, ids) = document.get_page_resources(page).map_err(|_| malformed())?;
    let resources = Resources {
        owner: page,
        dictionaries: direct
            .into_iter()
            .chain(
                ids.iter()
                    .map(|id| document.get_dictionary(*id))
                    .collect::<lopdf::Result<Vec<_>>>()
                    .map_err(|_| malformed())?,
            )
            .collect(),
    };
    let mut has_form = false;
    for operation in &content.operations {
        if operation.operator != "Do" {
            continue;
        }
        let name = operation
            .operands
            .first()
            .ok_or_else(malformed)?
            .as_name()
            .map_err(|_| malformed())?;
        let (_, object) = document
            .dereference(resource(document, &resources, b"XObject", name)?)
            .map_err(|_| malformed())?;
        let stream = object.as_stream().map_err(|_| malformed())?;
        has_form |= stream
            .dict
            .get(b"Subtype")
            .and_then(Object::as_name)
            .map_err(|_| malformed())?
            == b"Form";
    }
    if !has_form {
        return Ok(None);
    }
    let mut traversal = Traversal::new(document);
    traversal.visit(content, &resources, 0)?;
    Ok(Some(Expanded {
        content: Content {
            operations: traversal.operations,
        },
        fonts: traversal.fonts,
    }))
}

struct Traversal<'a> {
    document: &'a Document,
    operations: Vec<Operation>,
    fonts: BTreeMap<Vec<u8>, Dictionary>,
    font_names: BTreeMap<(ObjectId, Vec<u8>), Vec<u8>>,
    active: HashSet<ObjectId>,
    remaining_invocations: usize,
    remaining_bytes: usize,
    remaining_operations: usize,
}

impl<'a> Traversal<'a> {
    fn new(document: &'a Document) -> Self {
        Self {
            document,
            operations: Vec::new(),
            fonts: BTreeMap::new(),
            font_names: BTreeMap::new(),
            active: HashSet::new(),
            remaining_invocations: MAX_INVOCATIONS,
            remaining_bytes: MAX_EXPANDED,
            remaining_operations: MAX_OPERATIONS,
        }
    }

    fn push(&mut self, operation: Operation) -> AppResult<()> {
        self.remaining_operations = self
            .remaining_operations
            .checked_sub(1)
            .ok_or_else(malformed)?;
        self.operations.push(operation);
        Ok(())
    }

    fn visit(
        &mut self,
        content: &Content,
        resources: &Resources<'a>,
        depth: usize,
    ) -> AppResult<()> {
        let mut marked = 0usize;
        let mut graphics = 0usize;
        for operation in &content.operations {
            let mut operation = operation.clone();
            match operation.operator.as_str() {
                "q" => graphics += 1,
                "Q" => graphics = graphics.checked_sub(1).ok_or_else(malformed)?,
                "Tf" => {
                    let name = operation
                        .operands
                        .first()
                        .ok_or_else(malformed)?
                        .as_name()
                        .map_err(|_| malformed())?;
                    let key = (resources.owner, name.to_vec());
                    let unique = if let Some(name) = self.font_names.get(&key) {
                        name.clone()
                    } else {
                        let (_, font) = self
                            .document
                            .dereference(resource(self.document, resources, b"Font", name)?)
                            .map_err(|_| malformed())?;
                        let unique = format!("NyxFont{}", self.fonts.len()).into_bytes();
                        self.fonts.insert(
                            unique.clone(),
                            font.as_dict().map_err(|_| malformed())?.clone(),
                        );
                        self.font_names.insert(key, unique.clone());
                        unique
                    };
                    operation.operands[0] = Object::Name(unique);
                }
                "BMC" => marked += 1,
                "BDC" => {
                    marked += 1;
                    let properties = operation.operands.get(1).ok_or_else(malformed)?;
                    let (_, properties) = self
                        .document
                        .dereference(properties)
                        .map_err(|_| malformed())?;
                    let properties = if let Object::Name(name) = properties {
                        self.document
                            .dereference(resource(self.document, resources, b"Properties", name)?)
                            .map_err(|_| malformed())?
                            .1
                    } else {
                        properties
                    };
                    operation.operands[1] =
                        Object::Dictionary(properties.as_dict().map_err(|_| malformed())?.clone());
                }
                "EMC" => marked = marked.checked_sub(1).ok_or_else(malformed)?,
                "Do" => {
                    let name = operation
                        .operands
                        .first()
                        .ok_or_else(malformed)?
                        .as_name()
                        .map_err(|_| malformed())?;
                    let (id, object) = self
                        .document
                        .dereference(resource(self.document, resources, b"XObject", name)?)
                        .map_err(|_| malformed())?;
                    let stream = object.as_stream().map_err(|_| malformed())?;
                    if stream
                        .dict
                        .get(b"Subtype")
                        .and_then(Object::as_name)
                        .map_err(|_| malformed())?
                        != b"Form"
                    {
                        self.push(operation)?;
                        continue;
                    }
                    if depth >= MAX_DEPTH || self.remaining_invocations == 0 {
                        return Err(malformed());
                    }
                    // PDF streams are indirect objects; identity also lets the
                    // active recursion path reject aliases of the same cycle.
                    let id = id.ok_or_else(malformed)?;
                    if !self.active.insert(id) {
                        return Err(malformed());
                    }
                    self.remaining_invocations -= 1;
                    let bytes = decoded(stream, self.remaining_bytes)?;
                    self.remaining_bytes -= bytes.len();
                    let child = Content::decode(&bytes).map_err(|_| malformed())?;
                    let local = if let Ok(local) = stream.dict.get(b"Resources") {
                        let (_, local) =
                            self.document.dereference(local).map_err(|_| malformed())?;
                        Resources {
                            owner: id,
                            dictionaries: vec![local.as_dict().map_err(|_| malformed())?],
                        }
                    } else {
                        resources.clone()
                    };
                    self.push(Operation::new("q", vec![]))?;
                    if let Ok(matrix) = stream.dict.get(b"Matrix") {
                        let matrix = matrix.as_array().map_err(|_| malformed())?;
                        if matrix.len() != 6 || matrix.iter().any(|n| n.as_float().is_err()) {
                            return Err(malformed());
                        }
                        self.push(Operation::new("cm", matrix.clone()))?;
                    }
                    self.visit(&child, &local, depth + 1)?;
                    self.push(Operation::new("Q", vec![]))?;
                    self.active.remove(&id);
                    continue;
                }
                _ => {}
            }
            self.push(operation)?;
        }
        if marked != 0 || graphics != 0 {
            return Err(malformed());
        }
        Ok(())
    }
}

fn decoded(stream: &Stream, remaining: usize) -> AppResult<Vec<u8>> {
    let filters = if stream.dict.get(b"Filter").is_ok() {
        stream.filters().map_err(|_| malformed())?
    } else {
        vec![]
    };
    if filters.is_empty() {
        if stream.content.len() > remaining {
            return Err(malformed());
        }
        return Ok(stream.content.clone());
    }
    if filters != [b"FlateDecode".as_slice()] {
        return Err(malformed());
    }
    if let Ok(params) = stream.dict.get(b"DecodeParms")
        && !matches!(params, Object::Null)
    {
        let params = params.as_dict().map_err(|_| malformed())?;
        if params
            .get(b"Predictor")
            .and_then(Object::as_i64)
            .unwrap_or(1)
            != 1
        {
            return Err(malformed());
        }
    }
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(stream.content.as_slice())
        .take((remaining + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| malformed())?;
    if bytes.len() > remaining {
        return Err(malformed());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    fn fixture(heading: bool) -> (Document, ObjectId, ObjectId) {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let font = document
            .add_object(dictionary! {"Type"=>"Font", "Subtype"=>"Type1", "BaseFont"=>"Helvetica"});
        let form = document.add_object(Stream::new(dictionary! {
            "Type"=>"XObject", "Subtype"=>"Form", "BBox"=>vec![0.into(),0.into(),300.into(),220.into()],
            "Resources"=>dictionary! {"Font"=>dictionary! {"F"=>font}},
        }, b"BT /F 12 Tf 30 150 Td (Synthetic project responsibilities) Tj ET".to_vec()));
        let body = if heading {
            b"BT /F 12 Tf 30 185 Td (Synthetic heading) Tj ET /Fm Do".as_slice()
        } else {
            b"/Fm Do"
        };
        let content = document.add_object(Stream::new(dictionary! {}, body.to_vec()));
        let page = document.add_object(dictionary! {
            "Type"=>"Page", "Parent"=>pages, "MediaBox"=>vec![0.into(),0.into(),300.into(),220.into()],
            "Resources"=>dictionary! {"Font"=>dictionary! {"F"=>font}, "XObject"=>dictionary! {"Fm"=>form}},
            "Contents"=>content,
        });
        document.objects.insert(
            pages,
            Object::Dictionary(
                dictionary! {"Type"=>"Pages", "Kids"=>vec![page.into()], "Count"=>1},
            ),
        );
        let catalog = document.add_object(dictionary! {"Type"=>"Catalog", "Pages"=>pages});
        document.trailer.set("Root", catalog);
        (document, page, form)
    }

    fn page_resources(document: &mut Document, page: ObjectId) -> &mut Dictionary {
        document
            .get_object_mut(page)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .get_mut(b"Resources")
            .unwrap()
            .as_dict_mut()
            .unwrap()
    }

    fn form(document: &mut Document, id: ObjectId) -> &mut Stream {
        document
            .get_object_mut(id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
    }

    fn text(document: &Document, page: ObjectId) -> String {
        super::super::pdf_text::page_text(document, 1, page).unwrap()
    }

    #[tokio::test]
    async fn form_only_and_mixed_text_are_readable_in_both_worker_entry_points() {
        for heading in [false, true] {
            let (mut document, _, _) = fixture(heading);
            let mut bytes = Vec::new();
            document.save_to(&mut bytes).unwrap();
            let expected = if heading {
                "Synthetic heading\nSynthetic project responsibilities\n\n"
            } else {
                "Synthetic project responsibilities\n\n"
            };
            let shared = super::super::extract(bytes.clone(), "pdf".into())
                .await
                .unwrap();
            assert_eq!(shared.text, expected);
            assert_eq!(shared.pdf.as_ref().unwrap().text_pages, [1]);
            let ephemeral = super::super::extract_ephemeral(bytes, "pdf".into(), 1, 1)
                .await
                .unwrap();
            assert_eq!(ephemeral.text, expected);
            assert_eq!(
                (
                    ephemeral.page,
                    ephemeral.total_pages,
                    ephemeral.total_chunks
                ),
                (1, 1, 1)
            );
            assert!(!ephemeral.has_more);
        }
    }

    #[test]
    fn nested_forms_resolve_local_and_inherited_fonts_and_properties_in_drawing_order() {
        let (mut document, page, outer) = fixture(true);
        let inherited = document.add_object(Stream::new(dictionary! {
            "Type"=>"XObject", "Subtype"=>"Form", "BBox"=>vec![0.into(),0.into(),300.into(),220.into()],
        }, b"/Span /Alt BDC BT /F 12 Tf 30 100 Td (glyph) Tj ET EMC".to_vec()));
        let unicode = document.add_object(Stream::new(dictionary! {}, b"/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Test def\n/CMapType 2 def\n1 begincodespacerange\n<00> <FF>\nendcodespacerange\n1 beginbfchar\n<41> <4E2D6587>\nendbfchar\nendcmap\nCMapName currentdict /CMap defineresource pop\nend\nend".to_vec()));
        let local_font = document.add_object(dictionary! {"Type"=>"Font", "Subtype"=>"Type1", "BaseFont"=>"SyntheticSubset", "Encoding"=>"WinAnsiEncoding", "ToUnicode"=>unicode});
        let local = document.add_object(Stream::new(dictionary! {
            "Type"=>"XObject", "Subtype"=>"Form", "BBox"=>vec![0.into(),0.into(),300.into(),220.into()],
            "Resources"=>dictionary! {"Font"=>dictionary! {"F"=>local_font}},
        }, b"BT /F 12 Tf 30 50 Td (A) Tj ET".to_vec()));
        let inherited_font = page_resources(&mut document, page)
            .get(b"Font")
            .unwrap()
            .clone();
        form(&mut document,outer).dict.set("Resources",dictionary! {
            "Font"=>inherited_font,
            "XObject"=>dictionary! {"Child"=>inherited,"Local"=>local},
            "Properties"=>dictionary! {"Alt"=>dictionary! {"ActualText"=>lopdf::text_string("Inherited replacement")}},
        });
        form(&mut document, outer).set_plain_content(b"/Child Do /Local Do".to_vec());
        assert_eq!(
            text(&document, page),
            "Synthetic heading\nInherited replacement\n中文\n"
        );
    }

    #[test]
    fn siblings_and_alias_reuse_preserve_every_invocation_with_matrix_restoration() {
        let (mut document, page, form_id) = fixture(true);
        page_resources(&mut document, page)
            .get_mut(b"XObject")
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Alias", form_id);
        document.change_page_content(page,b"BT /F 12 Tf 30 185 Td (before) Tj ET /Fm Do q 1 0 0 1 0 -50 cm /Alias Do Q BT /F 12 Tf 30 10 Td (after) Tj ET".to_vec()).unwrap();
        assert_eq!(
            text(&document, page),
            "before\nSynthetic project responsibilities\nSynthetic project responsibilities\nafter\n"
        );
    }

    #[test]
    fn active_path_cycles_and_depth_limits_reject_instead_of_returning_partial_text() {
        let (mut document, page, form_id) = fixture(true);
        form(&mut document, form_id).dict.set(
            "Resources",
            dictionary! {"XObject"=>dictionary! {"Alias"=>form_id}},
        );
        form(&mut document, form_id).set_plain_content(b"/Alias Do".to_vec());
        assert!(super::super::pdf_text::page_text(&document, 1, page).is_err());

        let (mut document, page, mut child) = fixture(false);
        for _ in 1..MAX_DEPTH {
            child = document.add_object(Stream::new(dictionary! {
                "Type"=>"XObject", "Subtype"=>"Form", "Resources"=>dictionary! {"XObject"=>dictionary! {"Next"=>child}},
            },b"/Next Do".to_vec()));
        }
        page_resources(&mut document, page)
            .get_mut(b"XObject")
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Fm", child);
        assert_eq!(
            text(&document, page),
            "Synthetic project responsibilities\n"
        );
        let too_deep = document.add_object(Stream::new(dictionary! {
            "Type"=>"XObject", "Subtype"=>"Form", "Resources"=>dictionary! {"XObject"=>dictionary! {"Next"=>child}},
        },b"/Next Do".to_vec()));
        page_resources(&mut document, page)
            .get_mut(b"XObject")
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Fm", too_deep);
        assert!(super::super::pdf_text::page_text(&document, 1, page).is_err());
    }

    #[test]
    fn raw_and_flate_bytes_and_cumulative_operator_and_invocation_budgets_are_inclusive() {
        let (mut document, page, form_id) = fixture(false);
        let bytes = form(&mut document, form_id).content.clone();
        for compressed in [false, true] {
            if compressed {
                form(&mut document, form_id).compress().unwrap();
            }
            assert_eq!(
                decoded(form(&mut document, form_id), bytes.len()).unwrap(),
                bytes
            );
            assert!(decoded(form(&mut document, form_id), bytes.len() - 1).is_err());
        }
        let content = Content::decode(b"/Fm Do /Fm Do").unwrap();
        let dictionaries = vec![
            document
                .get_dictionary(page)
                .unwrap()
                .get(b"Resources")
                .unwrap()
                .as_dict()
                .unwrap(),
        ];
        let resources = Resources {
            owner: page,
            dictionaries,
        };
        for (byte_limit, operation_limit, invocations, accepted) in [
            (bytes.len() * 2, 14, 2, true),
            (bytes.len() * 2 - 1, 14, 2, false),
            (bytes.len() * 2, 13, 2, false),
            (bytes.len() * 2, 14, 1, false),
        ] {
            let mut traversal = Traversal::new(&document);
            traversal.remaining_bytes = byte_limit;
            traversal.remaining_operations = operation_limit;
            traversal.remaining_invocations = invocations;
            assert_eq!(traversal.visit(&content, &resources, 0).is_ok(), accepted);
        }
        let mut unsupported = Stream::new(dictionary! {"Filter"=>"LZWDecode"}, vec![]);
        assert!(decoded(&unsupported, MAX_EXPANDED).is_err());
        unsupported.dict.set("Filter", "FlateDecode");
        unsupported.set_content(b"not zlib".to_vec());
        assert!(decoded(&unsupported, MAX_EXPANDED).is_err());
    }

    #[tokio::test]
    async fn raster_forms_still_require_ocr_and_unsupported_forms_fail_sanitized() {
        let (mut document, _, form_id) = fixture(false);
        let image=document.add_object(Stream::new(dictionary! {
            "Type"=>"XObject","Subtype"=>"Image","Width"=>1,"Height"=>1,"ColorSpace"=>"DeviceRGB","BitsPerComponent"=>8,
        },vec![0,0,0]));
        form(&mut document, form_id).dict.set(
            "Resources",
            dictionary! {"XObject"=>dictionary! {"Raster"=>image}},
        );
        form(&mut document, form_id).set_plain_content(b"/Raster Do".to_vec());
        for unsupported in [false, true] {
            if unsupported {
                form(&mut document, form_id).dict.set("Filter", "LZWDecode");
            }
            let mut bytes = Vec::new();
            document.save_to(&mut bytes).unwrap();
            let result = super::super::extract_ephemeral(bytes, "pdf".into(), 1, 1).await;
            let error = match result {
                Err(error) => error,
                Ok(_) => panic!("expected classified refusal"),
            };
            assert_eq!(
                error.to_string(),
                if unsupported {
                    "TEXT_EXTRACTION_FAILED"
                } else {
                    "OCR_REQUIRED"
                }
            );
        }
    }
}
