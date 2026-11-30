//! Declared PDF glyph advances, used only when their source-code mapping is known.
use super::{PdfError, PdfResult, pdf_unread as malformed};
use lopdf::{Dictionary, Document, Object};
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Widths {
    // A constant range has one width; an explicit range has one per code.
    ranges: BTreeMap<u32, (u32, Vec<f32>)>,
    default: Option<f32>,
    pub code_bytes: Option<usize>,
}

impl Widths {
    pub fn load(document: &Document, font: &Dictionary) -> PdfResult<Self> {
        // Advances are ancillary to Unicode decoding. Discard the whole metric
        // model for this font if it is inconsistent; retain any hard failures.
        match Self::declared(document, font) {
            Err(PdfError::Unread) => Ok(Self::default()),
            result => result,
        }
    }

    fn declared(document: &Document, font: &Dictionary) -> PdfResult<Self> {
        let mut widths = Self::default();
        if font.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Type0") {
            // Identity-H maps two-byte source codes directly to horizontal CIDs.
            // Other CMaps and vertical writing need a separate advance model.
            if font
                .get_deref(b"Encoding", document)
                .and_then(Object::as_name)
                .ok()
                != Some(b"Identity-H")
            {
                return Ok(widths);
            }
            let descendants = font
                .get_deref(b"DescendantFonts", document)
                .and_then(Object::as_array)
                .map_err(|_| malformed())?;
            if descendants.len() != 1 {
                return Err(malformed());
            }
            let (_, descendant) = document
                .dereference(&descendants[0])
                .map_err(|_| malformed())?;
            let descendant = descendant.as_dict().map_err(|_| malformed())?;
            widths.code_bytes = Some(2);
            widths.default = Some(match descendant.get(b"DW") {
                Ok(value) => numeric(document, value)?,
                Err(_) => 1000.0,
            });
            if let Ok(value) = descendant.get_deref(b"W", document) {
                let mut entries = value.as_array().map_err(|_| malformed())?.iter();
                while let Some(start) = entries.next() {
                    let start = code(start)?;
                    let (_, next) = document
                        .dereference(entries.next().ok_or_else(malformed)?)
                        .map_err(|_| malformed())?;
                    if let Object::Array(values) = next {
                        if values.is_empty() {
                            return Err(malformed());
                        }
                        let end = start
                            .checked_add(u32::try_from(values.len() - 1).map_err(|_| malformed())?)
                            .ok_or_else(malformed)?;
                        widths.insert(
                            start,
                            end,
                            values
                                .iter()
                                .map(|v| numeric(document, v))
                                .collect::<PdfResult<_>>()?,
                        )?;
                    } else {
                        let end = code(next)?;
                        let width = numeric(document, entries.next().ok_or_else(malformed)?)?;
                        widths.insert(start, end, vec![width])?;
                    }
                }
            }
        } else {
            if !matches!(
                font.get(b"Subtype").and_then(Object::as_name).ok(),
                Some(b"Type1" | b"TrueType" | b"MMType1")
            ) {
                return Ok(widths);
            }
            widths.code_bytes = Some(1);
            if let Ok(value) = font.get_deref(b"Widths", document) {
                let values = value.as_array().map_err(|_| malformed())?;
                let first = code(font.get(b"FirstChar").map_err(|_| malformed())?)?;
                if !values.is_empty() {
                    let end = first
                        .checked_add(u32::try_from(values.len() - 1).map_err(|_| malformed())?)
                        .ok_or_else(malformed)?;
                    if end > 255 {
                        return Err(malformed());
                    }
                    widths.insert(
                        first,
                        end,
                        values
                            .iter()
                            .map(|v| numeric(document, v))
                            .collect::<PdfResult<_>>()?,
                    )?;
                }
            }
            if let Ok(descriptor) = font.get_deref(b"FontDescriptor", document) {
                let descriptor = descriptor.as_dict().map_err(|_| malformed())?;
                if let Ok(value) = descriptor.get(b"MissingWidth") {
                    widths.default = Some(numeric(document, value)?);
                }
            }
        }
        Ok(widths)
    }

    fn insert(&mut self, start: u32, end: u32, values: Vec<f32>) -> PdfResult<()> {
        if start > end
            || end > 65535
            || self
                .ranges
                .range(..=end)
                .next_back()
                .is_some_and(|(_, (previous_end, _))| *previous_end >= start)
        {
            return Err(malformed());
        }
        self.ranges.insert(start, (end, values));
        Ok(())
    }

    pub fn get(&self, code: u32) -> Option<f32> {
        if let Some((start, (end, values))) = self.ranges.range(..=code).next_back()
            && code <= *end
        {
            return values
                .get(if values.len() == 1 {
                    0
                } else {
                    (code - start) as usize
                })
                .copied();
        }
        self.default
    }
}

fn code(value: &Object) -> PdfResult<u32> {
    u32::try_from(value.as_i64().map_err(|_| malformed())?).map_err(|_| malformed())
}

fn numeric(document: &Document, value: &Object) -> PdfResult<f32> {
    let (_, value) = document.dereference(value).map_err(|_| malformed())?;
    let value = value.as_float().map_err(|_| malformed())?;
    if !value.is_finite() {
        return Err(malformed());
    }
    Ok(value)
}
