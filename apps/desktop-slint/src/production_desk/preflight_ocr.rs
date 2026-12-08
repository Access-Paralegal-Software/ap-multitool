//! Court PDF preflight and local OCR text.
//!
//! Preflight reads page content on this machine. It counts extractable text and image draws.
//! A page with an image and no extractable text is marked as needing OCR.
//! Local OCR writes caller-supplied page text into an invisible text layer.
//! The text must already be on this machine. This module does not contact a recognition service.
//! Form XObjects are not expanded.
//! Author: Alan Woodyard.

use std::collections::BTreeMap;

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId};
use serde::{Deserialize, Serialize};

use crate::licensing;
use crate::pdf_engine::{self, XObjectKind};

use super::{ActorRole, AuditEntry, DeskError, ProcessingMode};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightRequest {
    pub document_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightJob {
    pub seat: String,
    pub document_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PagePreflight {
    pub page: u32,
    pub text_char_count: u32,
    pub image_count: u32,
    pub needs_ocr: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightReport {
    pub document_label: String,
    pub input_sha256: String,
    pub page_count: u32,
    pub has_text_layer: bool,
    pub needs_ocr: bool,
    pub notes: Vec<String>,
    pub pages: Vec<PagePreflight>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrResult {
    pub input_sha256: String,
    pub output_sha256: String,
    pub pages_recognized: u32,
    pub text_char_count: u32,
    pub extracted_text: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageText {
    pub page: u32,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrPdf {
    pub bytes: Vec<u8>,
    pub result: OcrResult,
}

struct PageScan {
    page: u32,
    text: String,
    text_char_count: u32,
    image_count: u32,
    form_count: u32,
    unresolved: u32,
    needs_ocr: bool,
}

pub fn authorize_preflight(
    request: PreflightRequest,
    license_key: &str,
) -> Result<PreflightJob, DeskError> {
    let entitlement = super::require_module(license_key, licensing::MODULE_PREFLIGHT_OCR)?;
    let document_label = request.document_label.trim();
    let length = document_label.chars().count();
    if !(1..=256).contains(&length) {
        return Err(DeskError::Invalid(
            "Document label must be 1 to 256 characters.".to_string(),
        ));
    }
    Ok(PreflightJob {
        seat: entitlement.claims.seat,
        document_label: document_label.to_string(),
    })
}

pub fn reserved_preflight_report(input_sha256: &str) -> Result<PreflightReport, DeskError> {
    validate_sha256(input_sha256)?;
    Ok(PreflightReport {
        document_label: String::new(),
        input_sha256: input_sha256.to_string(),
        page_count: 0,
        has_text_layer: false,
        needs_ocr: false,
        notes: vec!["Page inspection is a later pass.".to_string()],
        pages: Vec::new(),
        summary: "Page inspection is a later pass.".to_string(),
    })
}

pub fn reserved_ocr_result(input_sha256: &str) -> Result<OcrResult, DeskError> {
    validate_sha256(input_sha256)?;
    Ok(OcrResult {
        input_sha256: input_sha256.to_string(),
        output_sha256: String::new(),
        pages_recognized: 0,
        text_char_count: 0,
        extracted_text: String::new(),
        detail: "OCR is a later pass.".to_string(),
    })
}

pub fn inspect_pdf(
    input: &[u8],
    document_label: &str,
    license_key: &str,
) -> Result<PreflightReport, DeskError> {
    let job = authorize_preflight(
        PreflightRequest {
            document_label: document_label.to_string(),
        },
        license_key,
    )?;
    let input_sha256 = pdf_engine::sha256_hex(input);
    let document = load_document(input)?;
    reject_encrypted(&document, "inspected")?;
    let scans = scan_document(&document)?;
    let pages = scans
        .iter()
        .map(|scan| PagePreflight {
            page: scan.page,
            text_char_count: scan.text_char_count,
            image_count: scan.image_count,
            needs_ocr: scan.needs_ocr,
        })
        .collect::<Vec<_>>();
    let notes = scans.iter().map(page_note).collect::<Vec<_>>();
    let has_text_layer = scans.iter().any(|scan| scan.text_char_count > 0);
    let needs_ocr = scans.iter().any(|scan| scan.needs_ocr);
    let page_count = u32::try_from(scans.len()).unwrap_or(u32::MAX);
    let mut report = PreflightReport {
        document_label: job.document_label,
        input_sha256,
        page_count,
        has_text_layer,
        needs_ocr,
        notes,
        pages,
        summary: String::new(),
    };
    report.summary = preflight_summary(&report);
    Ok(report)
}

pub fn apply_local_ocr(
    input: &[u8],
    license_key: &str,
    pages: &[PageText],
) -> Result<OcrPdf, DeskError> {
    super::require_module(license_key, licensing::MODULE_PREFLIGHT_OCR)?;
    let supplied = normalize_page_text(pages)?;
    let input_sha256 = pdf_engine::sha256_hex(input);
    let mut document = load_document(input)?;
    reject_encrypted(&document, "given a text layer")?;
    let scans = scan_document(&document)?;
    check_transcripts(&scans, &supplied)?;

    let bytes = if supplied.is_empty() {
        input.to_vec()
    } else {
        let font_id = document.add_object(lopdf::dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica"
        });
        for (page_number, text) in &supplied {
            let page_id = page_id(&document, *page_number)?;
            ensure_ocr_font(&mut document, page_id, font_id)?;
            document
                .add_page_contents(page_id, ocr_stream(text))
                .map_err(|err| {
                    DeskError::Pdf(format!("Could not write the OCR text layer: {err}"))
                })?;
        }
        pdf_engine::save_pdf_bytes(&mut document)
            .map_err(|err| DeskError::Pdf(format!("Could not write the PDF: {err}")))?
    };

    let mut extracted = Vec::new();
    let mut text_char_count = 0u32;
    let mut pages_recognized = 0u32;
    for scan in &scans {
        if let Some(text) = supplied.get(&scan.page) {
            extracted.push(text.clone());
            text_char_count = text_char_count.saturating_add(char_count(text));
            pages_recognized = pages_recognized.saturating_add(1);
        } else if scan.text_char_count > 0 {
            extracted.push(scan.text.clone());
            text_char_count = text_char_count.saturating_add(scan.text_char_count);
            pages_recognized = pages_recognized.saturating_add(1);
        }
    }
    let output_sha256 = pdf_engine::sha256_hex(&bytes);
    let extracted_text = extracted.join("\n");
    let detail = format!(
        "Local OCR report\nInput SHA-256: {input_sha256}\nOutput SHA-256: {output_sha256}\nPages recognized: {pages_recognized}\nText characters: {text_char_count}"
    );
    Ok(OcrPdf {
        bytes,
        result: OcrResult {
            input_sha256,
            output_sha256,
            pages_recognized,
            text_char_count,
            extracted_text,
            detail,
        },
    })
}

pub fn audit_for_preflight(
    report: &PreflightReport,
    actor_id: &str,
    role: ActorRole,
    matter_id: &str,
    mode: ProcessingMode,
) -> Result<AuditEntry, DeskError> {
    super::make_audit_entry(
        actor_id,
        role,
        matter_id,
        &report.input_sha256,
        &report.input_sha256,
        mode,
    )
}

pub fn audit_for_ocr(
    result: &OcrResult,
    actor_id: &str,
    role: ActorRole,
    matter_id: &str,
    mode: ProcessingMode,
) -> Result<AuditEntry, DeskError> {
    super::make_audit_entry(
        actor_id,
        role,
        matter_id,
        &result.input_sha256,
        &result.output_sha256,
        mode,
    )
}

fn normalize_page_text(pages: &[PageText]) -> Result<BTreeMap<u32, String>, DeskError> {
    let mut supplied = BTreeMap::new();
    for item in pages {
        if item.page == 0 {
            return Err(DeskError::Invalid(
                "OCR page is outside the document.".to_string(),
            ));
        }
        if !ocr_text_ok(&item.text) {
            return Err(DeskError::Invalid(
                "OCR text must be 1 to 500 printable ASCII characters.".to_string(),
            ));
        }
        if supplied.insert(item.page, item.text.clone()).is_some() {
            return Err(DeskError::Invalid(format!(
                "Duplicate OCR text for page {}.",
                item.page
            )));
        }
    }
    Ok(supplied)
}

fn check_transcripts(
    scans: &[PageScan],
    supplied: &BTreeMap<u32, String>,
) -> Result<(), DeskError> {
    for page in supplied.keys() {
        if !scans.iter().any(|scan| scan.page == *page) {
            return Err(DeskError::Invalid(
                "OCR page is outside the document.".to_string(),
            ));
        }
    }
    for scan in scans {
        let has_text = supplied.contains_key(&scan.page);
        if scan.needs_ocr && !has_text {
            return Err(DeskError::Invalid(format!(
                "Page {} needs local OCR text.",
                scan.page
            )));
        }
        if !scan.needs_ocr && has_text {
            if scan.text_char_count > 0 {
                return Err(DeskError::Invalid(format!(
                    "Page {} already has extractable text.",
                    scan.page
                )));
            }
            return Err(DeskError::Invalid(format!(
                "Page {} does not need OCR.",
                scan.page
            )));
        }
    }
    Ok(())
}

fn scan_document(document: &Document) -> Result<Vec<PageScan>, DeskError> {
    let pages = document.get_pages();
    if pages.is_empty() {
        return Err(DeskError::Pdf("PDF has no pages.".to_string()));
    }
    let mut scans = Vec::with_capacity(pages.len());
    for (page_number, page_id) in pages {
        scans.push(scan_page(document, page_number, page_id)?);
    }
    Ok(scans)
}

fn scan_page(
    document: &Document,
    page_number: u32,
    page_id: ObjectId,
) -> Result<PageScan, DeskError> {
    let bytes = pdf_engine::plain_page_content(document, page_id).map_err(DeskError::Pdf)?;
    let operations = if bytes.is_empty() {
        Vec::new()
    } else {
        Content::decode(&bytes)
            .map_err(|err| DeskError::Pdf(format!("Could not read page content: {err}")))?
            .operations
    };
    let mut text = String::new();
    let mut text_char_count = 0u32;
    let mut image_count = 0u32;
    let mut form_count = 0u32;
    let mut unresolved = 0u32;
    for operation in &operations {
        match operation.operator.as_str() {
            "Tj" | "'" | "\"" | "TJ" => {
                append_shown_text(operation, &mut text, &mut text_char_count)
            }
            "Do" => match operation.operands.first().and_then(name_text) {
                Some(name) => match pdf_engine::xobject_kind(document, page_id, &name) {
                    XObjectKind::Image(_) => image_count = image_count.saturating_add(1),
                    XObjectKind::Form(_) => form_count = form_count.saturating_add(1),
                    XObjectKind::Missing | XObjectKind::NotIndirect => {
                        unresolved = unresolved.saturating_add(1);
                    }
                    XObjectKind::Other(_) => {}
                },
                None => unresolved = unresolved.saturating_add(1),
            },
            "BI" => image_count = image_count.saturating_add(1),
            _ => {}
        }
    }
    let needs_ocr = text_char_count == 0 && image_count + form_count + unresolved > 0;
    Ok(PageScan {
        page: page_number,
        text,
        text_char_count,
        image_count,
        form_count,
        unresolved,
        needs_ocr,
    })
}

fn page_note(scan: &PageScan) -> String {
    if scan.needs_ocr {
        let mut parts = Vec::new();
        if scan.image_count > 0 {
            parts.push(format!("Images: {}.", scan.image_count));
        }
        if scan.form_count > 0 {
            parts.push(format!("Forms: {}.", scan.form_count));
        }
        if scan.unresolved > 0 {
            parts.push(format!("Unresolved XObjects: {}.", scan.unresolved));
        }
        format!("Page {} needs OCR. {}", scan.page, parts.join(" "))
    } else if scan.text_char_count > 0 {
        if scan.image_count > 0 {
            format!(
                "Page {} text characters: {}. Images: {}.",
                scan.page, scan.text_char_count, scan.image_count
            )
        } else {
            format!(
                "Page {} text characters: {}.",
                scan.page, scan.text_char_count
            )
        }
    } else {
        format!("Page {} has no extractable text and no image.", scan.page)
    }
}

fn preflight_summary(report: &PreflightReport) -> String {
    let text_layer = if report.has_text_layer { "yes" } else { "no" };
    let needs = if report.needs_ocr { "yes" } else { "no" };
    let mut lines = vec![
        "Court PDF preflight".to_string(),
        format!("Document: {}", report.document_label),
        format!("Input SHA-256: {}", report.input_sha256),
        format!("Pages: {}", report.page_count),
        format!("Text layer: {text_layer}"),
        format!("Needs OCR: {needs}"),
    ];
    lines.extend(report.notes.iter().cloned());
    lines.join("\n")
}

fn append_shown_text(operation: &Operation, text: &mut String, count: &mut u32) {
    match operation.operator.as_str() {
        "Tj" | "'" => {
            if let Some(bytes) = operation.operands.first().and_then(string_bytes) {
                push_text(text, count, bytes);
            }
        }
        "\"" => {
            if let Some(bytes) = operation.operands.get(2).and_then(string_bytes) {
                push_text(text, count, bytes);
            }
        }
        "TJ" => {
            if let Some(Object::Array(items)) = operation.operands.first() {
                for item in items {
                    if let Some(bytes) = string_bytes(item) {
                        push_text(text, count, bytes);
                    }
                }
            }
        }
        _ => {}
    }
}

fn push_text(text: &mut String, count: &mut u32, bytes: &[u8]) {
    let shown = String::from_utf8_lossy(bytes);
    *count = count.saturating_add(char_count(&shown));
    text.push_str(&shown);
}

fn page_id(document: &Document, page_number: u32) -> Result<ObjectId, DeskError> {
    document
        .get_pages()
        .get(&page_number)
        .copied()
        .ok_or_else(|| DeskError::Invalid("OCR page is outside the document.".to_string()))
}

enum FontSlot {
    MissingResources,
    MissingFont,
    InlineFont,
    FontRef(ObjectId),
}

fn ensure_ocr_font(
    document: &mut Document,
    page_id: ObjectId,
    font_id: ObjectId,
) -> Result<(), DeskError> {
    let slot = font_slot(document, page_id)?;
    match slot {
        FontSlot::MissingResources => {
            let page = document
                .get_object_mut(page_id)
                .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
            let dict = page
                .as_dict_mut()
                .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
            let mut fonts = Dictionary::new();
            fonts.set("APOcr", Object::Reference(font_id));
            let mut resources = Dictionary::new();
            resources.set("Font", Object::Dictionary(fonts));
            dict.set("Resources", Object::Dictionary(resources));
            Ok(())
        }
        FontSlot::MissingFont => {
            let resources = resources_mut(document, page_id)?;
            let mut fonts = Dictionary::new();
            fonts.set("APOcr", Object::Reference(font_id));
            resources.set("Font", Object::Dictionary(fonts));
            Ok(())
        }
        FontSlot::InlineFont => {
            let resources = resources_mut(document, page_id)?;
            match resources.get_mut(b"Font") {
                Ok(Object::Dictionary(fonts)) => {
                    fonts.set("APOcr", Object::Reference(font_id));
                    Ok(())
                }
                _ => Err(DeskError::Pdf(
                    "Font resource is not a dictionary.".to_string(),
                )),
            }
        }
        FontSlot::FontRef(id) => {
            let object = document
                .get_object_mut(id)
                .map_err(|_| DeskError::Pdf("Font dictionary is missing.".to_string()))?;
            let fonts = object
                .as_dict_mut()
                .map_err(|_| DeskError::Pdf("Font resource is not a dictionary.".to_string()))?;
            fonts.set("APOcr", Object::Reference(font_id));
            Ok(())
        }
    }
}

fn font_slot(document: &Document, page_id: ObjectId) -> Result<FontSlot, DeskError> {
    let page = document
        .get_object(page_id)
        .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
    let dict = page
        .as_dict()
        .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
    let resources = match dict.get(b"Resources") {
        Err(_) => return Ok(FontSlot::MissingResources),
        Ok(Object::Dictionary(resources)) => resources,
        Ok(Object::Reference(id)) => document
            .get_object(*id)
            .map_err(|_| DeskError::Pdf("Resource object is missing.".to_string()))?
            .as_dict()
            .map_err(|_| DeskError::Pdf("Resource object is not a dictionary.".to_string()))?,
        Ok(_) => {
            return Err(DeskError::Pdf(
                "Page resources are not a dictionary.".to_string(),
            ));
        }
    };
    match resources.get(b"Font") {
        Err(_) => Ok(FontSlot::MissingFont),
        Ok(Object::Dictionary(_)) => Ok(FontSlot::InlineFont),
        Ok(Object::Reference(id)) => Ok(FontSlot::FontRef(*id)),
        Ok(_) => Err(DeskError::Pdf(
            "Font resource is not a dictionary.".to_string(),
        )),
    }
}

fn resources_mut<'a>(
    document: &'a mut Document,
    page_id: ObjectId,
) -> Result<&'a mut Dictionary, DeskError> {
    let place = {
        let page = document
            .get_object(page_id)
            .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
        let dict = page
            .as_dict()
            .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
        match dict.get(b"Resources") {
            Ok(Object::Reference(id)) => Some(*id),
            Ok(Object::Dictionary(_)) => None,
            _ => {
                return Err(DeskError::Pdf(
                    "Page resources are not a dictionary.".to_string(),
                ));
            }
        }
    };
    if let Some(id) = place {
        return document
            .get_object_mut(id)
            .map_err(|_| DeskError::Pdf("Resource object is missing.".to_string()))?
            .as_dict_mut()
            .map_err(|_| DeskError::Pdf("Resource object is not a dictionary.".to_string()));
    }
    let page = document
        .get_object_mut(page_id)
        .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
    let dict = page
        .as_dict_mut()
        .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
    match dict.get_mut(b"Resources") {
        Ok(Object::Dictionary(resources)) => Ok(resources),
        _ => Err(DeskError::Pdf(
            "Page resources are not a dictionary.".to_string(),
        )),
    }
}

fn ocr_stream(text: &str) -> Vec<u8> {
    format!(
        "BT\n/APOcr 12 Tf\n3 Tr\n72 720 Td\n{} Tj\nET\n",
        pdf_literal(text)
    )
    .into_bytes()
}

fn pdf_literal(text: &str) -> String {
    let mut out = String::from("(");
    for byte in text.bytes() {
        match byte {
            b'(' | b')' | b'\\' => {
                out.push('\\');
                out.push(byte as char);
            }
            _ => out.push(byte as char),
        }
    }
    out.push(')');
    out
}

fn ocr_text_ok(text: &str) -> bool {
    let length = text.chars().count();
    (1..=500).contains(&length) && text.chars().all(|ch| ch.is_ascii_graphic() || ch == ' ')
}

fn char_count(text: &str) -> u32 {
    u32::try_from(text.chars().count()).unwrap_or(u32::MAX)
}

fn load_document(bytes: &[u8]) -> Result<Document, DeskError> {
    pdf_engine::load_pdf_bytes(bytes).map_err(DeskError::Pdf)
}

fn reject_encrypted(document: &Document, action: &str) -> Result<(), DeskError> {
    if document.trailer.has(b"Encrypt") {
        Err(DeskError::Pdf(format!("Encrypted PDFs are not {action}.")))
    } else {
        Ok(())
    }
}

fn string_bytes(object: &Object) -> Option<&[u8]> {
    match object {
        Object::String(bytes, _) => Some(bytes),
        _ => None,
    }
}

fn name_text(object: &Object) -> Option<String> {
    let bytes = object.as_name().ok()?;
    String::from_utf8(bytes.to_vec()).ok()
}

fn validate_sha256(value: &str) -> Result<(), DeskError> {
    super::require_sha256(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::licensing::{EVAL_KEY_UNEXPIRED, MODULE_PREFLIGHT_OCR};

    #[test]
    fn preflight_job_stays_local() {
        let job = authorize_preflight(
            PreflightRequest {
                document_label: "  motion.pdf  ".to_string(),
            },
            EVAL_KEY_UNEXPIRED,
        )
        .expect("job");
        assert_eq!(job.seat, "ALPHA-01");
        assert_eq!(job.document_label, "motion.pdf");
        let sha = "ab".repeat(32);
        let report = reserved_preflight_report(&sha).expect("report");
        assert_eq!(report.page_count, 0);
        assert_eq!(
            report.notes,
            vec!["Page inspection is a later pass.".to_string()]
        );
        let ocr = reserved_ocr_result(&sha).expect("ocr");
        assert_eq!(ocr.pages_recognized, 0);
        assert_eq!(ocr.detail, "OCR is a later pass.");
        assert_eq!(ocr.extracted_text, "");
        assert_eq!(MODULE_PREFLIGHT_OCR, "preflight_ocr");
        assert_eq!(
            authorize_preflight(
                PreflightRequest {
                    document_label: "  ".to_string(),
                },
                EVAL_KEY_UNEXPIRED,
            )
            .unwrap_err()
            .to_string(),
            "Document label must be 1 to 256 characters."
        );
    }
}
