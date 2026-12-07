//! Synthetic issue #3203 fixture and page-resource inheritance regressions.
use super::*;
use base64::Engine;
use lopdf::{Document, Object, ObjectId, dictionary};

// Exact synthetic fixture C from issue #3203; contains no customer document.
const ISSUE_3203_C: &str = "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QUFBQStBcmlhbCAvQ0lEVG9HSURNYXAgL0lkZW50aXR5IC9DSURTeXN0ZW1JbmZvIDw8IC9SZWdpc3RyeSAoQWRvYmUpIC9PcmRlcmluZyAoSWRlbnRpdHkpIC9TdXBwbGVtZW50IDAgPj4gL0RXIDU1NiAvRm9udERlc2NyaXB0b3IgOCAwIFIgPj4KZW5kb2JqCjcgMCBvYmoKPDwgL0xlbmd0aCA5MjEgPj4Kc3RyZWFtCi9DSURJbml0IC9Qcm9jU2V0IGZpbmRyZXNvdXJjZSBiZWdpbgoxMSBkaWN0IGJlZ2luCmJlZ2luY21hcAovQ0lEU3lzdGVtSW5mbyA8PCAvUmVnaXN0cnkgKEFkb2JlKSAvT3JkZXJpbmcgKFVDUykgL1N1cHBsZW1lbnQgMCA+PiBkZWYKL0NNYXBOYW1lIC9BZG9iZS1JZGVudGl0eS1VQ1MgZGVmCi9DTWFwVHlwZSAyIGRlZgoxIGJlZ2luY29kZXNwYWNlcmFuZ2UKPDAwMDA+PEZGRkY+CmVuZGNvZGVzcGFjZXJhbmdlCjQ2IGJlZ2luYmZjaGFyCjwwMDAxPjwwMDIwPgo8MDAwMj48MDAyOD4KPDAwMDM+PDAwMjk+CjwwMDA0PjwwMDJDPgo8MDAwNT48MDAyRD4KPDAwMDY+PDAwMkU+CjwwMDA3PjwwMDMwPgo8MDAwOD48MDAzMT4KPDAwMDk+PDAwMzI+CjwwMDBBPjwwMDM0Pgo8MDAwQj48MDAzNj4KPDAwMEM+PDAwM0E+CjwwMDBEPjwwMDQxPgo8MDAwRT48MDA0ND4KPDAwMEY+PDAwNDU+CjwwMDEwPjwwMDQ2Pgo8MDAxMT48MDA0Nz4KPDAwMTI+PDAwNDk+CjwwMDEzPjwwMDRFPgo8MDAxND48MDA0Rj4KPDAwMTU+PDAwNTA+CjwwMDE2PjwwMDUxPgo8MDAxNz48MDA1Mz4KPDAwMTg+PDAwNTQ+CjwwMDE5PjwwMDU1Pgo8MDAxQT48MDA1Nj4KPDAwMUI+PDAwNjE+CjwwMDFDPjwwMDYyPgo8MDAxRD48MDA2Mz4KPDAwMUU+PDAwNjQ+CjwwMDFGPjwwMDY1Pgo8MDAyMD48MDA2OD4KPDAwMjE+PDAwNjk+CjwwMDIyPjwwMDZDPgo8MDAyMz48MDA2RD4KPDAwMjQ+PDAwNkU+CjwwMDI1PjwwMDZGPgo8MDAyNj48MDA3MD4KPDAwMjc+PDAwNzE+CjwwMDI4PjwwMDcyPgo8MDAyOT48MDA3Mz4KPDAwMkE+PDAwNzQ+CjwwMDJCPjwwMDc1Pgo8MDAyQz48MDA3Nj4KPDAwMkQ+PDAwNzg+CjwwMDJFPjwwMDc5PgplbmRiZmNoYXIKZW5kY21hcApDTWFwTmFtZSBjdXJyZW50ZGljdCAvQ01hcCBkZWZpbmVyZXNvdXJjZSBwb3AKZW5kCmVuZAplbmRzdHJlYW0KZW5kb2JqCjggMCBvYmoKPDwgL1R5cGUgL0ZvbnREZXNjcmlwdG9yIC9Gb250TmFtZSAvQUFBQUFBK0FyaWFsIC9GbGFncyAzMiAvRm9udEJCb3ggWy02NjUgLTMyNSAyMDAwIDEwMDZdIC9JdGFsaWNBbmdsZSAwIC9Bc2NlbnQgOTA1IC9EZXNjZW50IC0yMTIgL0NhcEhlaWdodCA3MTYgL1N0ZW1WIDgwID4+CmVuZG9iagp4cmVmCjAgOQowMDAwMDAwMDAwIDY1NTM1IGYgCjAwMDAwMDAwMTUgMDAwMDAgbiAKMDAwMDAwMDA2NCAwMDAwMCBuIAowMDAwMDAwMTYwIDAwMDAwIG4gCjAwMDAwMDAyNDcgMDAwMDAgbiAKMDAwMDAwMTYwNCAwMDAwMCBuIAowMDAwMDAxNzQxIDAwMDAwIG4gCjAwMDAwMDE5NDggMDAwMDAgbiAKMDAwMDAwMjkyMCAwMDAwMCBuIAp0cmFpbGVyCjw8IC9TaXplIDkgL1Jvb3QgMSAwIFIgPj4Kc3RhcnR4cmVmCjMwOTUKJSVFT0YK";

pub(crate) fn issue_3203_c() -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(ISSUE_3203_C)
        .unwrap()
}

fn fixture_a() -> Vec<u8> {
    let mut document = Document::load_mem(&issue_3203_c()).unwrap();
    let resources = document
        .get_dictionary_mut((2, 0))
        .unwrap()
        .remove(b"Resources")
        .unwrap();
    document
        .get_dictionary_mut((3, 0))
        .unwrap()
        .set("Resources", resources);
    save(&mut document)
}

fn save(document: &mut Document) -> Vec<u8> {
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

#[test]
fn issue_3203_exact_fixture_c_matches_page_local_fixture_a() {
    let a = parse(&fixture_a(), "pdf").unwrap();
    let c = parse(&issue_3203_c(), "pdf").unwrap();
    println!(
        "A: text_chars={}, text_pages={:?}, unread_pages={:?}",
        a.text.chars().count(),
        a.pdf.as_ref().unwrap().text_pages,
        a.pdf.as_ref().unwrap().unread_pages
    );
    println!(
        "C: text_chars={}, text_pages={:?}, unread_pages={:?}",
        c.text.chars().count(),
        c.pdf.as_ref().unwrap().text_pages,
        c.pdf.as_ref().unwrap().unread_pages
    );
    assert!(a.text.contains("Q-TEST-0001"));
    assert_eq!(a.text.lines().filter(|s| !s.trim().is_empty()).count(), 8);
    assert_eq!(c.text, a.text);
    assert_eq!(c.pdf.as_ref().unwrap().text_pages, vec![1]);
    assert!(c.pdf.as_ref().unwrap().unread_pages.is_empty());
}
fn text_document(count: usize, unicode: bool) -> Document {
    use lopdf::Stream;
    let mut document = Document::with_version("1.7");
    let root = document.new_object_id();
    let mut font = dictionary! {"Type"=>"Font", "Subtype"=>"Type1", "BaseFont"=>"Helvetica", "Encoding"=>"WinAnsiEncoding"};
    if unicode {
        let cmap = document.add_object(Stream::new(
            dictionary! {},
            b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def
/CMapName /SyntheticResources def
/CMapType 2 def
1 begincodespacerange
<00> <FF>
endcodespacerange
1 beginbfrange
<20> <7E> <0020>
endbfrange
endcmap
CMapName currentdict /CMap defineresource pop
end
end"
            .to_vec(),
        ));
        font.set("ToUnicode", cmap);
    }
    let font = document.add_object(font);
    let mut kids = Vec::new();
    for page in 1..=count {
        let content = document.add_object(Stream::new(
            dictionary! {},
            format!("BT /F1 12 Tf (valid-page-{page}) Tj ET").into_bytes(),
        ));
        let page = document.add_object(dictionary! {"Type"=>"Page", "Parent"=>root, "Contents"=>content, "Resources"=>dictionary! {"Font"=>dictionary! {"F1"=>font}}});
        kids.push(page.into());
    }
    document.objects.insert(root, Object::Dictionary(dictionary! {"Type"=>"Pages", "Kids"=>kids, "Count"=>count as i64, "MediaBox"=>vec![0.into(),0.into(),300.into(),400.into()], "Rotate"=>90}));
    let catalog = document.add_object(dictionary! {"Type"=>"Catalog", "Pages"=>root});
    document.trailer.set("Root", catalog);
    document
}

fn root(document: &Document) -> ObjectId {
    document
        .catalog()
        .unwrap()
        .get(b"Pages")
        .unwrap()
        .as_reference()
        .unwrap()
}

fn inherit(document: &mut Document, indirect: bool) -> ObjectId {
    let pages = document.get_pages();
    let resources = document
        .get_dictionary_mut(pages[&1])
        .unwrap()
        .remove(b"Resources")
        .unwrap();
    for page in pages.values() {
        document
            .get_dictionary_mut(*page)
            .unwrap()
            .remove(b"Resources");
    }
    let resources = if indirect {
        Object::Reference(document.add_object(resources))
    } else {
        resources
    };
    let root = root(document);
    document
        .get_dictionary_mut(root)
        .unwrap()
        .set("Resources", resources);
    root
}

#[test]
fn multilevel_inline_and_indirect_resources_preserve_both_font_paths() {
    for unicode in [false, true] {
        for indirect in [false, true] {
            let mut document = text_document(1, unicode);
            let baseline = parse(&save(&mut document), "pdf").unwrap();
            assert_eq!(baseline.text.trim(), "valid-page-1", "unicode={unicode}");
            assert!(baseline.pdf.as_ref().unwrap().unread_pages.is_empty());
            let root = inherit(&mut document, indirect);
            let page = document.get_pages()[&1];
            let middle = document.add_object(dictionary! {"Type"=>"Pages", "Parent"=>root, "Kids"=>vec![page.into()], "Count"=>1});
            document
                .get_dictionary_mut(root)
                .unwrap()
                .set("Kids", vec![Object::Reference(middle)]);
            document
                .get_dictionary_mut(page)
                .unwrap()
                .set("Parent", middle);
            // Null, direct or indirect, is absent and must not shadow the root.
            let null = document.add_object(Object::Null);
            document
                .get_dictionary_mut(middle)
                .unwrap()
                .set("Resources", Object::Reference(null));
            document
                .get_dictionary_mut(page)
                .unwrap()
                .set("Resources", Object::Null);
            let inherited = parse(&save(&mut document), "pdf").unwrap();
            assert_eq!(
                inherited.text, baseline.text,
                "unicode={unicode}, indirect={indirect}"
            );
            assert!(inherited.pdf.as_ref().unwrap().unread_pages.is_empty());
        }
    }
}

#[test]
fn page_resources_shadow_the_entire_parent_dictionary_for_both_font_paths() {
    for unicode in [false, true] {
        for indirect in [false, true] {
            let mut document = text_document(1, unicode);
            let page = document.get_pages()[&1];
            let local = document
                .get_dictionary(page)
                .unwrap()
                .get(b"Resources")
                .unwrap()
                .clone();
            let font = local
                .as_dict()
                .unwrap()
                .get(b"Font")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"F1")
                .unwrap()
                .clone();
            let parent = Object::Dictionary(dictionary! {"Font"=>dictionary! {"F2"=>font}});
            let parent = if indirect {
                Object::Reference(document.add_object(parent))
            } else {
                parent
            };
            let root = root(&document);
            document
                .get_dictionary_mut(root)
                .unwrap()
                .set("Resources", parent);
            // F2 exists only in the parent. It must not leak through the leaf's
            // whole Resources dictionary, in either standard or Unicode decoding.
            document
                .change_page_content(page, b"BT /F2 12 Tf (must-not-be-inherited) Tj ET".to_vec())
                .unwrap();
            let parsed = parse(&save(&mut document), "pdf").unwrap();
            assert!(parsed.text.trim().is_empty());
            assert_eq!(parsed.pdf.as_ref().unwrap().unread_pages, vec![1]);
        }
    }
}

#[test]
fn nearest_ancestor_resources_shadow_older_resources_and_preserve_other_attributes() {
    let mut document = text_document(1, false);
    let root = inherit(&mut document, false);
    let page = document.get_pages()[&1];
    let middle = document.add_object(dictionary! {"Type"=>"Pages", "Parent"=>root, "Kids"=>vec![page.into()], "Count"=>1, "Resources"=>dictionary! {}});
    document
        .get_dictionary_mut(root)
        .unwrap()
        .set("Kids", vec![Object::Reference(middle)]);
    document
        .get_dictionary_mut(page)
        .unwrap()
        .set("Parent", middle);
    let before = document.get_dictionary(root).unwrap().clone();
    let pages = document.get_pages();
    assert!(pdf_resources::normalize(&mut document, &pages).is_empty());
    let after = document.get_dictionary(root).unwrap();
    assert_eq!(
        after.get(b"MediaBox").unwrap(),
        before.get(b"MediaBox").unwrap()
    );
    assert_eq!(
        after.get(b"Rotate").unwrap(),
        before.get(b"Rotate").unwrap()
    );
    assert!(document.get_page_fonts(page).unwrap().is_empty());
    assert!(
        pdf_text::page_text(&document, 1, page)
            .unwrap()
            .trim()
            .is_empty()
    );
}

#[test]
fn two_hundred_pages_share_one_hoisted_inline_dictionary() {
    let mut document = text_document(MAX_PDF_PAGES, false);
    let root = inherit(&mut document, false);
    let original = document
        .get_dictionary(root)
        .unwrap()
        .get(b"Resources")
        .unwrap()
        .clone();
    let count = document.objects.len();
    let pages = document.get_pages();
    assert!(pdf_resources::normalize(&mut document, &pages).is_empty());
    assert_eq!(document.objects.len(), count + 1);
    let shared = document
        .get_dictionary(pages[&1])
        .unwrap()
        .get(b"Resources")
        .unwrap()
        .as_reference()
        .unwrap();
    assert_eq!(document.get_object(shared).unwrap(), &original);
    for page in pages.values() {
        assert_eq!(
            document
                .get_dictionary(*page)
                .unwrap()
                .get(b"Resources")
                .unwrap(),
            &Object::Reference(shared)
        );
    }
    assert!(
        document
            .get_dictionary(root)
            .unwrap()
            .get(b"Resources")
            .is_err()
    );
    // A second pass allocates nothing and leaves the references unchanged.
    assert!(pdf_resources::normalize(&mut document, &pages).is_empty());
    assert_eq!(document.objects.len(), count + 1);
}

#[test]
fn inherited_indirect_resources_are_reused_and_unrelated_dictionaries_are_untouched() {
    let mut document = text_document(2, false);
    let root = inherit(&mut document, true);
    let resources = document
        .get_dictionary(root)
        .unwrap()
        .get(b"Resources")
        .unwrap()
        .clone();
    let unrelated = document.add_object(dictionary! {"Type"=>"Pages", "Resources"=>17});
    let count = document.objects.len();
    let pages = document.get_pages();
    assert!(pdf_resources::normalize(&mut document, &pages).is_empty());
    assert_eq!(document.objects.len(), count);
    for page in pages.values() {
        assert_eq!(
            document
                .get_dictionary(*page)
                .unwrap()
                .get(b"Resources")
                .unwrap(),
            &resources
        );
    }
    assert_eq!(
        document
            .get_dictionary(unrelated)
            .unwrap()
            .get(b"Resources")
            .unwrap(),
        &Object::Integer(17)
    );
}

#[test]
fn malformed_nearest_resources_are_page_scoped_and_never_fall_through() {
    for value in [
        Object::Integer(7),
        Object::Name(b"invalid".to_vec()),
        Object::Reference((9999, 0)),
    ] {
        let mut document = text_document(3, false);
        let root = inherit(&mut document, false);
        let page = document.get_pages()[&2];
        document
            .get_dictionary_mut(page)
            .unwrap()
            .set("Resources", value);
        let bytes = save(&mut document);
        let parsed = parse(&bytes, "pdf").unwrap();
        assert_eq!(parsed.pdf.as_ref().unwrap().text_pages, vec![1, 3]);
        assert_eq!(parsed.pdf.as_ref().unwrap().unread_pages, vec![2]);
        assert!(parsed.text.contains("valid-page-1"));
        assert!(parsed.text.contains("valid-page-3"));
        assert!(!parsed.text.contains("valid-page-2"));
        assert_eq!(
            parse_document(&bytes, "pdf", Some(2))
                .err()
                .unwrap()
                .to_string(),
            malformed().to_string()
        );
        assert!(parse_document(&bytes, "pdf", Some(1)).is_ok());
        // The ancestor used by the other pages remains a valid dictionary.
        assert!(
            document
                .get_dictionary(root)
                .unwrap()
                .get(b"Resources")
                .unwrap()
                .as_dict()
                .is_ok()
        );
    }
}

#[test]
fn cyclic_and_overdeep_resource_references_are_page_scoped() {
    for length in [1, 66] {
        let mut document = text_document(2, false);
        let page = document.get_pages()[&2];
        let first = document.new_object_id();
        let mut current = first;
        for _ in 1..length {
            let next = document.new_object_id();
            document.objects.insert(current, Object::Reference(next));
            current = next;
        }
        document.objects.insert(
            current,
            if length == 1 {
                Object::Reference(first)
            } else {
                Object::Dictionary(dictionary! {})
            },
        );
        document
            .get_dictionary_mut(page)
            .unwrap()
            .set("Resources", Object::Reference(first));
        let parsed = parse(&save(&mut document), "pdf").unwrap();
        assert_eq!(parsed.pdf.as_ref().unwrap().text_pages, vec![1]);
        assert_eq!(parsed.pdf.as_ref().unwrap().unread_pages, vec![2]);
    }
}

#[test]
fn parent_cycles_wrong_types_and_depth_overruns_are_page_scoped() {
    for case in ["cycle", "wrong_type", "dangling", "depth"] {
        let mut document = text_document(3, false);
        let page = document.get_pages()[&2];
        let parent = match case {
            "cycle" => page,
            "wrong_type" => {
                document.add_object(dictionary! {"Type"=>"Other", "Resources"=>dictionary! {}})
            }
            "dangling" => (9999, 0),
            _ => {
                let mut parent = root(&document);
                for _ in 0..64 {
                    parent = document.add_object(dictionary! {"Type"=>"Pages", "Parent"=>parent});
                }
                parent
            }
        };
        document
            .get_dictionary_mut(page)
            .unwrap()
            .set("Parent", parent);
        let bytes = save(&mut document);
        let parsed = parse(&bytes, "pdf").unwrap();
        assert_eq!(
            parsed.pdf.as_ref().unwrap().text_pages,
            vec![1, 3],
            "{case}"
        );
        assert_eq!(parsed.pdf.as_ref().unwrap().unread_pages, vec![2], "{case}");
        assert!(parse_document(&bytes, "pdf", Some(2)).is_err());
    }
}

#[test]
fn sixty_four_pages_ancestors_and_absent_resources_are_accepted() {
    let mut document = text_document(1, false);
    let page = document.get_pages()[&1];
    let mut parent = root(&document);
    for _ in 1..64 {
        parent = document.add_object(dictionary! {"Type"=>"Pages", "Parent"=>parent});
    }
    document
        .get_dictionary_mut(page)
        .unwrap()
        .set("Parent", parent);
    let parsed = parse(&save(&mut document), "pdf").unwrap();
    assert_eq!(parsed.text.trim(), "valid-page-1");
    document
        .get_dictionary_mut(page)
        .unwrap()
        .remove(b"Resources");
    document.change_page_content(page, b"q Q".to_vec()).unwrap();
    let pages = document.get_pages();
    assert!(pdf_resources::normalize(&mut document, &pages).is_empty());
    assert!(document.get_page_fonts(page).unwrap().is_empty());
}

#[test]
fn forms_and_named_actual_text_use_inherited_page_resources() {
    use lopdf::Stream;
    for unicode in [false, true] {
        let mut document = text_document(1, unicode);
        let page = document.get_pages()[&1];
        let content = document.get_page_content(page).unwrap();
        let form = document.add_object(Stream::new(dictionary! {"Type"=>"XObject", "Subtype"=>"Form", "BBox"=>vec![0.into(),0.into(),300.into(),400.into()]}, content));
        document
            .get_dictionary_mut(page)
            .unwrap()
            .get_mut(b"Resources")
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("XObject", dictionary! {"Fm"=>form});
        document
            .change_page_content(page, b"/Fm Do".to_vec())
            .unwrap();
        inherit(&mut document, false);
        assert_eq!(
            parse(&save(&mut document), "pdf").unwrap().text.trim(),
            "valid-page-1"
        );
    }
    let mut document = text_document(1, true);
    let page = document.get_pages()[&1];
    document
        .get_dictionary_mut(page)
        .unwrap()
        .get_mut(b"Resources")
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "Properties",
            dictionary! {"P1"=>dictionary! {"ActualText"=>Object::string_literal("replacement")}},
        );
    document
        .change_page_content(
            page,
            b"/Span /P1 BDC BT /F1 12 Tf (ignored) Tj ET EMC".to_vec(),
        )
        .unwrap();
    inherit(&mut document, false);
    assert_eq!(
        parse(&save(&mut document), "pdf").unwrap().text.trim(),
        "replacement"
    );
}

#[tokio::test]
async fn issue_3203_shared_upload_and_ephemeral_workers_read_exact_fixture() {
    let expected = parse(&fixture_a(), "pdf").unwrap().text.clone();
    let upload = extract(issue_3203_c(), "pdf".into()).await.unwrap();
    assert_eq!(upload.text, expected);
    assert_eq!(upload.pdf.as_ref().unwrap().text_pages, vec![1]);
    assert!(upload.pdf.as_ref().unwrap().unread_pages.is_empty());
    let ephemeral = extract_ephemeral(issue_3203_c(), "pdf".into(), 1, 1)
        .await
        .unwrap();
    assert_eq!(ephemeral.text, expected);
    assert_eq!(
        (
            ephemeral.page,
            ephemeral.total_pages,
            ephemeral.chunk,
            ephemeral.total_chunks
        ),
        (1, 1, 1, 1)
    );
}

#[test]
fn page_owned_resources_keep_existing_extraction_and_ignore_older_malformed_values() {
    for unicode in [false, true] {
        let mut document = text_document(1, unicode);
        let page = document.get_pages()[&1];
        let expected = pdf_text::page_text(&document, 1, page).unwrap();
        assert_eq!(expected.trim(), "valid-page-1", "unicode={unicode}");
        let original = document
            .get_dictionary(page)
            .unwrap()
            .get(b"Resources")
            .unwrap()
            .clone();
        let count = document.objects.len();
        let pages = document.get_pages();
        assert!(pdf_resources::normalize(&mut document, &pages).is_empty());
        assert_eq!(document.objects.len(), count);
        assert_eq!(
            document
                .get_dictionary(page)
                .unwrap()
                .get(b"Resources")
                .unwrap(),
            &original
        );
        assert_eq!(pdf_text::page_text(&document, 1, page).unwrap(), expected);
        let root = root(&document);
        document
            .get_dictionary_mut(root)
            .unwrap()
            .set("Resources", 17);
        assert_eq!(
            parse(&save(&mut document), "pdf").unwrap().text.trim(),
            expected.trim()
        );
    }
}

// B deliberately precedes A so a stale max_id = B - 1 makes the old first
// hoist overwrite B before its own page is normalized.
fn two_inline_resource_owners() -> (Document, ObjectId, ObjectId) {
    let mut document = text_document(3, false);
    let pages = document.get_pages();
    let root = root(&document);
    let first_resources = document
        .get_dictionary_mut(pages[&1])
        .unwrap()
        .remove(b"Resources")
        .unwrap();
    let second_resources = document
        .get_dictionary_mut(pages[&2])
        .unwrap()
        .remove(b"Resources")
        .unwrap();
    let second = document.add_object(dictionary! {"Type"=>"Pages", "Parent"=>root, "Kids"=>vec![pages[&2].into()], "Count"=>1, "Resources"=>second_resources});
    let first = document.add_object(dictionary! {"Type"=>"Pages", "Parent"=>root, "Kids"=>vec![pages[&1].into()], "Count"=>1, "Resources"=>first_resources});
    document
        .get_dictionary_mut(pages[&1])
        .unwrap()
        .set("Parent", first);
    document
        .get_dictionary_mut(pages[&2])
        .unwrap()
        .set("Parent", second);
    document.get_dictionary_mut(root).unwrap().set(
        "Kids",
        vec![
            Object::Reference(first),
            Object::Reference(second),
            Object::Reference(pages[&3]),
        ],
    );
    (document, first, second)
}

#[test]
fn hoisting_uses_actual_object_numbers_without_overwriting_either_inline_owner() {
    let (mut document, first, second) = two_inline_resource_owners();
    document.max_id = second.0 - 1;
    let original = document.objects.clone();
    let largest = original.keys().next_back().unwrap().0;
    let pages = document.get_pages();
    assert!(pdf_resources::normalize(&mut document, &pages).is_empty());
    assert_eq!(document.objects.len(), original.len() + 2);
    assert_eq!(document.max_id, largest + 2);
    for owner in [first, second] {
        let mut expected = original[&owner].clone();
        expected.as_dict_mut().unwrap().remove(b"Resources");
        assert_eq!(document.objects[&owner], expected);
    }
    for (id, object) in original {
        if id != first && id != second && !pages.values().any(|page| *page == id) {
            assert_eq!(document.objects[&id], object);
        }
    }
    for (page, id) in pages {
        assert_eq!(
            pdf_text::page_text(&document, page, id).unwrap().trim(),
            format!("valid-page-{page}")
        );
        if page <= 2 {
            assert!(
                document
                    .get_dictionary(id)
                    .unwrap()
                    .get(b"Resources")
                    .unwrap()
                    .as_reference()
                    .unwrap()
                    .0
                    > largest
            );
        }
    }
}

#[test]
fn exhausted_hoist_ids_affect_only_inheriting_pages_without_wrapping() {
    for declared_max in [u32::MAX - 1, u32::MAX] {
        let (mut document, _, _) = two_inline_resource_owners();
        document.max_id = declared_max;
        let count = document.objects.len();
        let pages = document.get_pages();
        let unread = pdf_resources::normalize(&mut document, &pages);
        let expected = if declared_max == u32::MAX {
            vec![pages[&1], pages[&2]]
        } else {
            vec![pages[&2]]
        };
        assert_eq!(unread, expected.into_iter().collect());
        assert_eq!(
            document.objects.len(),
            count + usize::from(declared_max < u32::MAX)
        );
        assert_eq!(document.max_id, u32::MAX);
        assert!(!document.objects.contains_key(&(0, 0)));
        if declared_max < u32::MAX {
            assert_eq!(
                pdf_text::page_text(&document, 1, pages[&1]).unwrap().trim(),
                "valid-page-1"
            );
        }
        assert_eq!(
            pdf_text::page_text(&document, 3, pages[&3]).unwrap().trim(),
            "valid-page-3"
        );
    }

    let (mut document, _, second) = two_inline_resource_owners();
    document.max_id = second.0 - 1;
    let sentinel = Object::string_literal("existing highest-number object");
    document.objects.insert((u32::MAX, 0), sentinel.clone());
    let count = document.objects.len();
    let pages = document.get_pages();
    assert_eq!(
        pdf_resources::normalize(&mut document, &pages),
        [pages[&1], pages[&2]].into_iter().collect()
    );
    assert_eq!(document.objects.len(), count);
    assert_eq!(document.objects[&(u32::MAX, 0)], sentinel);
    assert_eq!(
        pdf_text::page_text(&document, 3, pages[&3]).unwrap().trim(),
        "valid-page-3"
    );
}

#[test]
fn missing_root_type_preserves_page_owned_resources_and_text() {
    for null in [false, true] {
        let mut document = text_document(1, false);
        let root = root(&document);
        document.get_dictionary_mut(root).unwrap().remove(b"Type");
        if null {
            document
                .get_dictionary_mut(root)
                .unwrap()
                .set("Type", Object::Null);
        }
        let page = document.get_pages()[&1];
        let expected = pdf_text::page_text(&document, 1, page).unwrap();
        let parsed = parse(&save(&mut document), "pdf").unwrap();
        assert_eq!(parsed.text.trim(), expected.trim());
        assert_eq!(parsed.text.trim(), "valid-page-1");
        assert_eq!(parsed.pdf.as_ref().unwrap().text_pages, vec![1]);
        assert!(parsed.pdf.as_ref().unwrap().unread_pages.is_empty());
    }
}
