//! Give all PDF consumers the same nearest-whole page resource dictionary.
use super::{PdfResult, pdf_unread};
use lopdf::{Document, Object, ObjectId};
use std::collections::{BTreeMap, HashMap, HashSet};

const MAX_DEPTH: usize = 64;

#[derive(Clone, Copy)]
enum Resources {
    Own,
    InheritedInline(ObjectId),
    Indirect(ObjectId),
    Empty,
}

/// Resolve before mutating ancestors. An inherited inline dictionary is moved
/// into one shared indirect object, never cloned once for every page.
///
/// Invalid resources/ancestry are page failures. Callers must skip those pages
/// before invoking lopdf, whose resource traversal has no depth budget and
/// otherwise silently ignores some malformed resource values.
pub(super) fn normalize(
    document: &mut Document,
    pages: &BTreeMap<u32, ObjectId>,
) -> HashSet<ObjectId> {
    let mut ancestors = HashSet::new();
    let resolved: Vec<_> = pages
        .values()
        .map(|&page| (page, nearest(document, page, &mut ancestors)))
        .collect();
    let mut hoisted = HashMap::new();
    let mut unread = HashSet::new();
    for (page, result) in resolved {
        let resources = match result {
            Ok(Resources::Own) => continue,
            Ok(Resources::InheritedInline(owner)) => {
                let id = *hoisted.entry(owner).or_insert_with(|| {
                    // Resolution verified this inline dictionary. Moving it
                    // preserves its allocation even for a 200-page document.
                    let resources = document
                        .get_dictionary_mut(owner)
                        .expect("resolved resource owner")
                        .remove(b"Resources")
                        .expect("resolved inline resources");
                    document.add_object(resources)
                });
                Object::Reference(id)
            }
            Ok(Resources::Indirect(id)) => Object::Reference(id),
            Ok(Resources::Empty) => Object::Dictionary(lopdf::Dictionary::new()),
            Err(_) => {
                unread.insert(page);
                continue;
            }
        };
        document
            .get_dictionary_mut(page)
            .expect("resolved page dictionary")
            .set("Resources", resources);
    }
    // lopdf unions ancestor resources, including when the leaf has its own
    // dictionary. Erase only visited /Pages resources after resolving all leaves
    // so the standard-font, Unicode, marked-content and Form paths agree.
    for ancestor in ancestors {
        document
            .get_dictionary_mut(ancestor)
            .expect("resolved Pages ancestor")
            .remove(b"Resources");
    }
    unread
}

fn nearest(
    document: &Document,
    page: ObjectId,
    ancestors: &mut HashSet<ObjectId>,
) -> PdfResult<Resources> {
    let mut seen = HashSet::new();
    let mut current = page;
    let mut nearest = None;
    for depth in 0..=MAX_DEPTH {
        if !seen.insert(current) {
            return Err(pdf_unread());
        }
        let dictionary = document
            .objects
            .get(&current)
            .ok_or_else(pdf_unread)?
            .as_dict()
            .map_err(|_| pdf_unread())?;
        if depth != 0 {
            if dictionary.get(b"Type").and_then(Object::as_name).ok() != Some(b"Pages") {
                return Err(pdf_unread());
            }
            ancestors.insert(current);
        }
        if nearest.is_none()
            && let Ok(value) = dictionary.get(b"Resources")
        {
            // A null dictionary entry is absent, even through a reference.
            let value = dereference(document, value)?;
            if !matches!(value, Object::Null) {
                value.as_dict().map_err(|_| pdf_unread())?;
                nearest = Some(match dictionary.get(b"Resources").unwrap() {
                    Object::Reference(id) => Resources::Indirect(*id),
                    _ if depth == 0 => Resources::Own,
                    _ => Resources::InheritedInline(current),
                });
            }
        }
        // Validate the entire parent path even after finding Resources: lopdf
        // still traverses it when consuming the normalized page dictionary.
        match dictionary.get(b"Parent") {
            Err(_) | Ok(Object::Null) => return Ok(nearest.unwrap_or(Resources::Empty)),
            Ok(Object::Reference(parent)) if depth < MAX_DEPTH => current = *parent,
            _ => return Err(pdf_unread()),
        }
    }
    Err(pdf_unread())
}

fn dereference<'a>(document: &'a Document, mut value: &'a Object) -> PdfResult<&'a Object> {
    let mut seen = HashSet::new();
    while let Object::Reference(id) = value {
        if seen.len() >= MAX_DEPTH || !seen.insert(*id) {
            return Err(pdf_unread());
        }
        value = document.objects.get(id).ok_or_else(pdf_unread)?;
    }
    Ok(value)
}
