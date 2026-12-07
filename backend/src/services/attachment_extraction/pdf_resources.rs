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
    // A loaded document's declared xref size can understate its stored object
    // numbers. Never let lopdf's unchecked max_id + 1 replace an existing node.
    let mut last_id = document
        .max_id
        .max(document.objects.keys().next_back().map_or(0, |id| id.0));
    let mut hoisted = HashMap::new();
    let mut unread = HashSet::new();
    for (page, result) in resolved {
        let resources = match result {
            Ok(Resources::Own) => continue,
            Ok(Resources::InheritedInline(owner)) => {
                let id = *hoisted.entry(owner).or_insert_with(|| {
                    let number = last_id.checked_add(1)?;
                    // Move each dictionary once, after reserving a fresh ID.
                    // Exhaustion or a failed mutation affects only its pages.
                    let resources = document
                        .get_dictionary_mut(owner)
                        .ok()?
                        .remove(b"Resources")?;
                    resources.as_dict().ok()?;
                    let id = (number, 0);
                    document.objects.insert(id, resources);
                    document.max_id = number;
                    last_id = number;
                    Some(id)
                });
                let Some(id) = id else {
                    unread.insert(page);
                    continue;
                };
                Object::Reference(id)
            }
            Ok(Resources::Indirect(id)) => Object::Reference(id),
            Ok(Resources::Empty) => Object::Dictionary(lopdf::Dictionary::new()),
            Err(_) => {
                unread.insert(page);
                continue;
            }
        };
        match document.get_dictionary_mut(page) {
            Ok(dictionary) => dictionary.set("Resources", resources),
            Err(_) => {
                unread.insert(page);
            }
        }
    }
    // lopdf unions ancestor resources, including when the leaf has its own
    // dictionary. Erase only visited /Pages resources after resolving all leaves
    // so the standard-font, Unicode, marked-content and Form paths agree.
    for ancestor in ancestors {
        if let Ok(dictionary) = document.get_dictionary_mut(ancestor) {
            dictionary.remove(b"Resources");
        }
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
            match dictionary.get(b"Type") {
                Err(_) | Ok(Object::Null) => {}
                Ok(Object::Name(name)) if name == b"Pages" => {}
                _ => return Err(pdf_unread()),
            }
            ancestors.insert(current);
        }
        if nearest.is_none()
            && let Ok(resource) = dictionary.get(b"Resources")
        {
            // A null dictionary entry is absent, even through a reference.
            let value = dereference(document, resource)?;
            if !matches!(value, Object::Null) {
                value.as_dict().map_err(|_| pdf_unread())?;
                nearest = Some(match resource {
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
