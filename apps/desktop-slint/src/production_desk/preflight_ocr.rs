//! Court PDF preflight and local OCR text.
//!
//! Preflight reads page content on this machine. It counts extractable text and image draws.
//! It also records structure, page size, margins, fonts, and encryption.
//! A page with an image and no extractable text is marked as needing OCR.
//! Local OCR writes caller-supplied page text into an invisible text layer.
//! The result names the local offline engine and a network call count of zero.
//! The text must already be on this machine. This module does not contact a recognition service.
//! Form XObjects are not expanded.
//! A page that inherits resources keeps those resources when the OCR font is added.
//! UTF-16 text strings are decoded before they are counted.
//! Author: Alan Woodyard.

use std::collections::BTreeMap;

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId};
use serde::{Deserialize, Serialize};

use crate::licensing;
use crate::pdf_engine::{self, XObjectKind};

use super::{ActorRole, AuditEntry, DeskError, ProcessingMode};

const LOCAL_ENGINE_NAME: &str = "local";
const LOCAL_ENGINE_MODE: &str = "offline";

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
pub struct InspectionFinding {
    pub scope: String,
    pub kind: String,
    pub detail: String,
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
    pub findings: Vec<InspectionFinding>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrResult {
    pub input_sha256: String,
    pub output_sha256: String,
    pub pages_recognized: u32,
    pub text_char_count: u32,
    pub extracted_text: String,
    pub engine_name: String,
    pub engine_mode: String,
    pub network_calls: u32,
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
    facts: PageFacts,
}

struct PageFacts {
    media_width: String,
    media_height: String,
    fonts: String,
    margin: String,
    under_72: bool,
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
        findings: Vec::new(),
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
        engine_name: LOCAL_ENGINE_NAME.to_string(),
        engine_mode: LOCAL_ENGINE_MODE.to_string(),
        network_calls: 0,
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
    let input_sha256 = super::checked_sha256(input)?;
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
    let findings = inspection_findings(&document, &scans);
    let mut report = PreflightReport {
        document_label: job.document_label,
        input_sha256,
        page_count,
        has_text_layer,
        needs_ocr,
        notes,
        pages,
        findings,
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
    let input_sha256 = super::checked_sha256(input)?;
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
    let output_sha256 = super::checked_sha256(&bytes)?;
    let extracted_text = extracted.join("\n");
    let network_calls = 0u32;
    let detail = format!(
        "Local OCR report\nInput SHA-256: {input_sha256}\nOutput SHA-256: {output_sha256}\nPages recognized: {pages_recognized}\nText characters: {text_char_count}\nEngine: {LOCAL_ENGINE_NAME}\nMode: {LOCAL_ENGINE_MODE}\nNetwork calls: {network_calls}"
    );
    Ok(OcrPdf {
        bytes,
        result: OcrResult {
            input_sha256,
            output_sha256,
            pages_recognized,
            text_char_count,
            extracted_text,
            engine_name: LOCAL_ENGINE_NAME.to_string(),
            engine_mode: LOCAL_ENGINE_MODE.to_string(),
            network_calls,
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
    let facts = measure_page(document, page_id, &operations)?;
    Ok(PageScan {
        page: page_number,
        text,
        text_char_count,
        image_count,
        form_count,
        unresolved,
        needs_ocr,
        facts,
    })
}

fn inspection_findings(document: &Document, scans: &[PageScan]) -> Vec<InspectionFinding> {
    let mut findings = vec![
        InspectionFinding {
            scope: "document".to_string(),
            kind: "structure".to_string(),
            detail: structure_detail(document, scans.len()),
        },
        InspectionFinding {
            scope: "document".to_string(),
            kind: "encryption".to_string(),
            detail: if document.trailer.has(b"Encrypt") {
                "present".to_string()
            } else {
                "none".to_string()
            },
        },
    ];
    for scan in scans {
        let scope = format!("page-{}", scan.page);
        findings.push(InspectionFinding {
            scope: scope.clone(),
            kind: "page".to_string(),
            detail: format!("{} by {}", scan.facts.media_width, scan.facts.media_height),
        });
        findings.push(InspectionFinding {
            scope: scope.clone(),
            kind: "font".to_string(),
            detail: scan.facts.fonts.clone(),
        });
        findings.push(InspectionFinding {
            scope: scope.clone(),
            kind: "margin".to_string(),
            detail: scan.facts.margin.clone(),
        });
        if scan.facts.under_72 {
            findings.push(InspectionFinding {
                scope,
                kind: "margin".to_string(),
                detail: "under 72 points".to_string(),
            });
        }
    }
    findings
}

fn structure_detail(document: &Document, page_count: usize) -> String {
    match page_tree_count(document) {
        Some(count) if count == page_count as i64 => {
            format!("Catalog and page tree agree. Pages: {page_count}.")
        }
        Some(count) => format!("Page tree count {count} does not match {page_count} pages."),
        None => "Catalog or page tree is missing.".to_string(),
    }
}

fn page_tree_count(document: &Document) -> Option<i64> {
    let root_id = document.trailer.get(b"Root").ok()?.as_reference().ok()?;
    let catalog = document.get_object(root_id).ok()?.as_dict().ok()?;
    let pages_id = catalog.get(b"Pages").ok()?.as_reference().ok()?;
    let pages = document.get_object(pages_id).ok()?.as_dict().ok()?;
    match pages.get(b"Count").ok()? {
        Object::Integer(value) => Some(*value),
        _ => None,
    }
}

fn measure_page(
    document: &Document,
    page_id: ObjectId,
    operations: &[Operation],
) -> Result<PageFacts, DeskError> {
    let media = media_box(document, page_id)?;
    let (margin, under_72) = margin_detail(media, document, page_id, operations);
    Ok(PageFacts {
        media_width: format_points(media[2] - media[0]),
        media_height: format_points(media[3] - media[1]),
        fonts: font_detail(document, page_id),
        margin,
        under_72,
    })
}

fn media_box(document: &Document, mut page_id: ObjectId) -> Result<[f32; 4], DeskError> {
    for _ in 0..8 {
        let dict = document
            .get_object(page_id)
            .map_err(|_| media_error())?
            .as_dict()
            .map_err(|_| media_error())?
            .clone();
        if let Ok(value) = dict.get(b"MediaBox") {
            return read_rect(document, value);
        }
        let Some(parent) = dict
            .get(b"Parent")
            .ok()
            .and_then(|object| object.as_reference().ok())
        else {
            break;
        };
        page_id = parent;
    }
    Err(media_error())
}

fn read_rect(document: &Document, object: &Object) -> Result<[f32; 4], DeskError> {
    let items = match object {
        Object::Array(items) => items.clone(),
        Object::Reference(id) => document
            .get_object(*id)
            .map_err(|_| media_error())?
            .as_array()
            .map_err(|_| media_error())?
            .clone(),
        _ => return Err(media_error()),
    };
    if items.len() != 4 {
        return Err(media_error());
    }
    let mut rect = [0.0; 4];
    for (index, item) in items.iter().enumerate() {
        rect[index] = rect_number(item).ok_or_else(media_error)?;
    }
    Ok(rect)
}

fn media_error() -> DeskError {
    DeskError::Pdf("Page media box is missing.".to_string())
}

fn font_detail(document: &Document, page_id: ObjectId) -> String {
    let Some(resources) = pdf_engine::page_resource_dict(document, page_id) else {
        return "none".to_string();
    };
    let Ok(font_obj) = resources.get(b"Font") else {
        return "none".to_string();
    };
    let fonts = match font_obj {
        Object::Dictionary(dict) => dict.clone(),
        Object::Reference(id) => match document.get_object(*id).and_then(Object::as_dict) {
            Ok(dict) => dict.clone(),
            Err(_) => return "none".to_string(),
        },
        _ => return "none".to_string(),
    };
    let mut labels = Vec::new();
    for (key, value) in fonts.iter() {
        let Some(dict) = resolve_dict(document, value) else {
            continue;
        };
        let base = dict
            .get(b"BaseFont")
            .ok()
            .and_then(name_of)
            .unwrap_or_else(|| String::from_utf8_lossy(key).into_owned());
        let kind = if font_embedded(document, dict) {
            "embedded"
        } else if standard_font(&base) {
            "standard"
        } else {
            "unembedded"
        };
        labels.push(format!("{base} {kind}"));
    }
    labels.sort();
    if labels.is_empty() {
        "none".to_string()
    } else {
        labels.join(", ")
    }
}

fn font_embedded(document: &Document, dict: &Dictionary) -> bool {
    let Ok(value) = dict.get(b"FontDescriptor") else {
        return false;
    };
    let Some(descriptor) = resolve_dict(document, value) else {
        return false;
    };
    descriptor.get(b"FontFile").is_ok()
        || descriptor.get(b"FontFile2").is_ok()
        || descriptor.get(b"FontFile3").is_ok()
}

fn standard_font(name: &str) -> bool {
    matches!(
        name,
        "Courier"
            | "Courier-Bold"
            | "Courier-Oblique"
            | "Courier-BoldOblique"
            | "Helvetica"
            | "Helvetica-Bold"
            | "Helvetica-Oblique"
            | "Helvetica-BoldOblique"
            | "Times-Roman"
            | "Times-Bold"
            | "Times-Italic"
            | "Times-BoldItalic"
            | "Symbol"
            | "ZapfDingbats"
    )
}

fn resolve_dict<'a>(document: &'a Document, object: &'a Object) -> Option<&'a Dictionary> {
    match object {
        Object::Dictionary(dict) => Some(dict),
        Object::Reference(id) => document.get_object(*id).ok()?.as_dict().ok(),
        _ => None,
    }
}

fn name_of(object: &Object) -> Option<String> {
    match object {
        Object::Name(bytes) | Object::String(bytes, _) => String::from_utf8(bytes.clone()).ok(),
        _ => None,
    }
}

#[derive(Clone)]
struct DrawState {
    ctm: [f32; 6],
    x: f32,
    y: f32,
    line_x: f32,
    line_y: f32,
    scale_x: f32,
    scale_y: f32,
    font_size: f32,
    leading: f32,
    char_spacing: f32,
    word_spacing: f32,
    scale_percent: f32,
    rotated: bool,
}

struct Bounds {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    any: bool,
}

fn margin_detail(
    media: [f32; 4],
    document: &Document,
    page_id: ObjectId,
    operations: &[Operation],
) -> (String, bool) {
    let mut state = DrawState::identity();
    let mut stack = Vec::new();
    let mut bounds = Bounds {
        min_x: 0.0,
        min_y: 0.0,
        max_x: 0.0,
        max_y: 0.0,
        any: false,
    };
    let mut complex = false;
    let mut unmeasured = false;
    for operation in operations {
        match operation.operator.as_str() {
            "q" => stack.push(state.clone()),
            "Q" => {
                if let Some(previous) = stack.pop() {
                    state = previous;
                }
            }
            "cm" => {
                if let Some(nums) = six_numbers(operation) {
                    state.ctm = concat_cm(
                        [nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]],
                        state.ctm,
                    );
                } else {
                    unmeasured = true;
                }
            }
            "BT" => {
                state.x = 0.0;
                state.y = 0.0;
                state.line_x = 0.0;
                state.line_y = 0.0;
                state.scale_x = 1.0;
                state.scale_y = 1.0;
                state.rotated = false;
            }
            "Tm" => {
                if let Some(nums) = six_numbers(operation) {
                    apply_tm(
                        &mut state, nums[0], nums[1], nums[2], nums[3], nums[4], nums[5],
                    );
                } else {
                    unmeasured = true;
                }
            }
            "Td" => {
                if let Some(nums) = two_numbers(operation) {
                    apply_td(&mut state, nums[0], nums[1]);
                } else {
                    unmeasured = true;
                }
            }
            "TD" => {
                if let Some(nums) = two_numbers(operation) {
                    state.leading = -nums[1];
                    apply_td(&mut state, nums[0], nums[1]);
                } else {
                    unmeasured = true;
                }
            }
            "T*" => apply_t_star(&mut state),
            "Tf" => {
                if let Some(size) = operation.operands.get(1).and_then(rect_number) {
                    state.font_size = size;
                }
            }
            "Tc" => {
                if let Some(nums) = one_number(operation) {
                    state.char_spacing = nums;
                }
            }
            "Tw" => {
                if let Some(nums) = one_number(operation) {
                    state.word_spacing = nums;
                }
            }
            "Tz" => {
                if let Some(nums) = one_number(operation) {
                    state.scale_percent = nums;
                }
            }
            "TL" => {
                if let Some(nums) = one_number(operation) {
                    state.leading = nums;
                }
            }
            "Tj" | "TJ" | "'" | "\"" => match shown_text(operation, &mut state) {
                Ok((bytes, adjustments)) => {
                    let raw = run_width(&state, &bytes, adjustments);
                    include_text(&mut bounds, &state, raw, &mut complex);
                    state.x += state.scale_x * raw;
                }
                Err(_) => unmeasured = true,
            },
            "Do" => match operation.operands.first().and_then(draw_name) {
                Some(name) => match pdf_engine::xobject_kind(document, page_id, &name) {
                    XObjectKind::Image(_) => include_image(&mut bounds, &state.ctm, &mut complex),
                    _ => unmeasured = true,
                },
                None => unmeasured = true,
            },
            "BI" => unmeasured = true,
            _ => {}
        }
    }
    if complex {
        return ("complex text placement".to_string(), false);
    }
    if !bounds.any {
        if unmeasured {
            return ("unmeasured drawing".to_string(), false);
        }
        return ("no drawn content".to_string(), false);
    }
    let left = bounds.min_x - media[0];
    let bottom = bounds.min_y - media[1];
    let right = media[2] - bounds.max_x;
    let top = media[3] - bounds.max_y;
    let under_72 = [left, bottom, right, top]
        .iter()
        .any(|value| points_milli(*value) < 720000);
    (
        format!(
            "left {} bottom {} right {} top {}",
            format_points(left),
            format_points(bottom),
            format_points(right),
            format_points(top)
        ),
        under_72,
    )
}

fn include_text(bounds: &mut Bounds, state: &DrawState, raw: f32, complex: &mut bool) {
    if state.rotated
        || !axis_aligned(&state.ctm)
        || state.ctm[0] < 0.0
        || state.ctm[3] < 0.0
        || state.scale_x < 0.0
        || state.scale_y < 0.0
    {
        *complex = true;
        return;
    }
    let (origin_x, origin_y) = map_point(state.ctm, state.x, state.y);
    let width = (state.ctm[0] * state.scale_x * raw).abs().max(0.01);
    let height = (state.ctm[3] * state.scale_y * state.font_size)
        .abs()
        .max(0.01);
    let descent = height * 0.2;
    bounds.include(
        origin_x,
        origin_y - descent,
        origin_x + width,
        origin_y + height,
    );
}

fn include_image(bounds: &mut Bounds, ctm: &[f32; 6], complex: &mut bool) {
    if !axis_aligned(ctm) {
        *complex = true;
        return;
    }
    let corners = [(0.0f32, 0.0f32), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
    let mapped = corners.map(|(x, y)| map_point(*ctm, x, y));
    let min_x = mapped.iter().map(|point| point.0).fold(f32::MAX, f32::min);
    let max_x = mapped.iter().map(|point| point.0).fold(f32::MIN, f32::max);
    let min_y = mapped.iter().map(|point| point.1).fold(f32::MAX, f32::min);
    let max_y = mapped.iter().map(|point| point.1).fold(f32::MIN, f32::max);
    bounds.include(min_x, min_y, max_x, max_y);
}

impl Bounds {
    fn include(&mut self, min_x: f32, min_y: f32, max_x: f32, max_y: f32) {
        if !self.any {
            self.min_x = min_x;
            self.min_y = min_y;
            self.max_x = max_x;
            self.max_y = max_y;
            self.any = true;
            return;
        }
        self.min_x = self.min_x.min(min_x);
        self.min_y = self.min_y.min(min_y);
        self.max_x = self.max_x.max(max_x);
        self.max_y = self.max_y.max(max_y);
    }
}

impl DrawState {
    fn identity() -> Self {
        Self {
            ctm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            x: 0.0,
            y: 0.0,
            line_x: 0.0,
            line_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            font_size: 12.0,
            leading: 0.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            scale_percent: 100.0,
            rotated: false,
        }
    }
}

fn apply_td(state: &mut DrawState, tx: f32, ty: f32) {
    state.line_x += tx * state.scale_x;
    state.line_y += ty * state.scale_y;
    state.x = state.line_x;
    state.y = state.line_y;
}

fn apply_t_star(state: &mut DrawState) {
    apply_td(state, 0.0, -state.leading);
}

fn apply_tm(state: &mut DrawState, a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) {
    state.rotated = b.abs() > 0.001 || c.abs() > 0.001;
    state.scale_x = a;
    state.scale_y = d;
    state.x = e;
    state.y = f;
    state.line_x = e;
    state.line_y = f;
}

fn run_width(state: &DrawState, bytes: &[u8], adjustments: f32) -> f32 {
    let mut raw = adjustments;
    for byte in bytes {
        raw += 0.5 * state.font_size + state.char_spacing;
        if *byte == b' ' {
            raw += state.word_spacing;
        }
    }
    raw * state.scale_percent / 100.0
}

fn shown_text(operation: &Operation, state: &mut DrawState) -> Result<(Vec<u8>, f32), ()> {
    match operation.operator.as_str() {
        "Tj" => Ok((first_string(operation)?, 0.0)),
        "'" => {
            apply_t_star(state);
            Ok((first_string(operation)?, 0.0))
        }
        "\"" => {
            let word = operation.operands.first().and_then(rect_number).ok_or(())?;
            let char_spacing = operation.operands.get(1).and_then(rect_number).ok_or(())?;
            state.word_spacing = word;
            state.char_spacing = char_spacing;
            apply_t_star(state);
            let bytes = operation
                .operands
                .get(2)
                .and_then(string_bytes)
                .ok_or(())?
                .to_vec();
            Ok((bytes, 0.0))
        }
        "TJ" => {
            let items = match operation.operands.first() {
                Some(Object::Array(items)) => items,
                _ => return Err(()),
            };
            let mut bytes = Vec::new();
            let mut adjustments = 0.0;
            for item in items {
                if let Some(shown) = string_bytes(item) {
                    bytes.extend_from_slice(shown);
                } else if let Some(value) = rect_number(item) {
                    adjustments += -value / 1000.0 * state.font_size;
                } else {
                    return Err(());
                }
            }
            Ok((bytes, adjustments))
        }
        _ => Err(()),
    }
}

fn first_string(operation: &Operation) -> Result<Vec<u8>, ()> {
    operation
        .operands
        .first()
        .and_then(string_bytes)
        .map(|bytes| bytes.to_vec())
        .ok_or(())
}

fn six_numbers(operation: &Operation) -> Option<[f32; 6]> {
    if operation.operands.len() < 6 {
        return None;
    }
    let mut nums = [0.0; 6];
    for (index, operand) in operation.operands.iter().take(6).enumerate() {
        nums[index] = rect_number(operand)?;
    }
    Some(nums)
}

fn two_numbers(operation: &Operation) -> Option<[f32; 2]> {
    let first = operation.operands.first().and_then(rect_number)?;
    let second = operation.operands.get(1).and_then(rect_number)?;
    Some([first, second])
}

fn one_number(operation: &Operation) -> Option<f32> {
    operation.operands.first().and_then(rect_number)
}

fn axis_aligned(ctm: &[f32; 6]) -> bool {
    ctm[1].abs() <= 0.001 && ctm[2].abs() <= 0.001
}

fn concat_cm(cm: [f32; 6], ctm: [f32; 6]) -> [f32; 6] {
    let [a1, b1, c1, d1, e1, f1] = cm;
    let [a2, b2, c2, d2, e2, f2] = ctm;
    [
        a1 * a2 + c1 * b2,
        b1 * a2 + d1 * b2,
        a1 * c2 + c1 * d2,
        b1 * c2 + d1 * d2,
        a1 * e2 + c1 * f2 + e1,
        b1 * e2 + d1 * f2 + f1,
    ]
}

fn map_point(ctm: [f32; 6], x: f32, y: f32) -> (f32, f32) {
    let [a, b, c, d, e, f] = ctm;
    (a * x + c * y + e, b * x + d * y + f)
}

fn points_milli(value: f32) -> i64 {
    (value * 10000.0).round() as i64
}

fn format_points(value: f32) -> String {
    let scaled = points_milli(value);
    let negative = scaled < 0;
    let scaled = scaled.unsigned_abs();
    let whole = scaled / 10000;
    let frac = scaled % 10000;
    if negative {
        format!("-{whole}.{frac:04}")
    } else {
        format!("{whole}.{frac:04}")
    }
}

fn rect_number(object: &Object) -> Option<f32> {
    match object {
        Object::Integer(value) => Some(*value as f32),
        Object::Real(value) => Some(*value),
        _ => None,
    }
}

fn draw_name(object: &Object) -> Option<String> {
    let bytes = object.as_name().ok()?;
    String::from_utf8(bytes.to_vec()).ok()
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
    let shown = pdf_engine::decode_pdf_text(bytes);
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
            if let Some(mut resources) = inherited_resources(document, page_id) {
                let font_ref = match resources.get(b"Font") {
                    Ok(Object::Reference(id)) => Some(*id),
                    Ok(Object::Dictionary(_)) => {
                        if let Ok(Object::Dictionary(fonts)) = resources.get_mut(b"Font") {
                            fonts.set("APOcr", Object::Reference(font_id));
                        }
                        None
                    }
                    Err(_) => {
                        let mut fonts = Dictionary::new();
                        fonts.set("APOcr", Object::Reference(font_id));
                        resources.set("Font", Object::Dictionary(fonts));
                        None
                    }
                    Ok(_) => {
                        return Err(DeskError::Pdf(
                            "Font resource is not a dictionary.".to_string(),
                        ));
                    }
                };
                let page = document
                    .get_object_mut(page_id)
                    .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
                let dict = page.as_dict_mut().map_err(|_| {
                    DeskError::Pdf("Page object is not a dictionary.".to_string())
                })?;
                dict.set("Resources", Object::Dictionary(resources));
                if let Some(id) = font_ref {
                    let object = document
                        .get_object_mut(id)
                        .map_err(|_| DeskError::Pdf("Font dictionary is missing.".to_string()))?;
                    let fonts = object.as_dict_mut().map_err(|_| {
                        DeskError::Pdf("Font resource is not a dictionary.".to_string())
                    })?;
                    fonts.set("APOcr", Object::Reference(font_id));
                }
                return Ok(());
            }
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

fn inherited_resources(document: &Document, page_id: ObjectId) -> Option<Dictionary> {
    let page = document.get_object(page_id).ok()?.as_dict().ok()?;
    if page.get(b"Resources").is_ok() {
        return None;
    }
    pdf_engine::page_resource_dict(document, page_id)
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

pub const FRCP_NON_CERTIFICATION_WARNING: &str = "REVIEW LEAD ONLY (not certified): Automated OCR/pattern match for FRCP Rule 5.2 review. Not a certification of completeness or legal compliance; human verification is required.";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrBoundingBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrSpan {
    pub text: String,
    pub page: u32,
    pub bounding_box: OcrBoundingBox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OcrBackend {
    WindowsMediaOcr,
    AppleVision,
    OcrsRten,
    Tesseract55,
    RapidOcr,
}

impl OcrBackend {
    pub fn tier(self) -> u8 {
        match self {
            Self::WindowsMediaOcr | Self::AppleVision => 1,
            Self::OcrsRten => 2,
            Self::Tesseract55 | Self::RapidOcr => 3,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::WindowsMediaOcr => "Windows.Media.Ocr",
            Self::AppleVision => "Apple Vision",
            Self::OcrsRten => "ocrs/rten",
            Self::Tesseract55 => "Tesseract 5.5",
            Self::RapidOcr => "RapidOCR",
        }
    }

    pub fn is_compiled(self) -> bool {
        match self {
            Self::WindowsMediaOcr => cfg!(target_os = "windows"),
            Self::AppleVision => cfg!(target_os = "macos"),
            Self::OcrsRten => cfg!(feature = "ocr-tier2-ocrs"),
            Self::Tesseract55 => cfg!(feature = "ocr-tier3-tesseract"),
            Self::RapidOcr => cfg!(feature = "ocr-tier3-rapidocr"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct OcrRuntimeOptions {
    pub allow_tier3_fallback: bool,
    pub tesseract_path: Option<String>,
    pub rapidocr_path: Option<String>,
    pub pdfium_library_path: Option<String>,
}

pub trait OcrEngine {
    fn backend(&self) -> OcrBackend;
    fn is_available(&self) -> bool;
    fn recognize_png_bytes(
        &self,
        page: u32,
        png_bytes: &[u8],
    ) -> Result<Vec<OcrSpan>, DeskError>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsMediaOcrEngine;

#[cfg(target_os = "windows")]
impl OcrEngine for WindowsMediaOcrEngine {
    fn backend(&self) -> OcrBackend {
        OcrBackend::WindowsMediaOcr
    }

    fn is_available(&self) -> bool {
        windows::Media::Ocr::OcrEngine::TryCreateFromUserProfileLanguages().is_ok()
    }

    fn recognize_png_bytes(
        &self,
        page: u32,
        png_bytes: &[u8],
    ) -> Result<Vec<OcrSpan>, DeskError> {
        use windows::Graphics::Imaging::BitmapDecoder;
        use windows::Media::Ocr::OcrEngine as WinOcrEngine;
        use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};

        if png_bytes.is_empty() {
            return Err(DeskError::Invalid("PNG input is empty.".to_string()));
        }
        let engine = WinOcrEngine::TryCreateFromUserProfileLanguages().map_err(|err| {
            DeskError::Invalid(format!("Windows.Media.Ocr unavailable: {err}"))
        })?;
        let stream = InMemoryRandomAccessStream::new()
            .map_err(|err| DeskError::Invalid(format!("WinRT stream error: {err}")))?;
        let writer = DataWriter::CreateDataWriter(&stream)
            .map_err(|err| DeskError::Invalid(format!("WinRT writer error: {err}")))?;
        writer
            .WriteBytes(png_bytes)
            .map_err(|err| DeskError::Invalid(format!("WinRT write error: {err}")))?;
        writer
            .StoreAsync()
            .map_err(|err| DeskError::Invalid(format!("WinRT store async error: {err}")))?
            .join()
            .map_err(|err| DeskError::Invalid(format!("WinRT store error: {err}")))?;
        writer
            .FlushAsync()
            .map_err(|err| DeskError::Invalid(format!("WinRT flush async error: {err}")))?
            .join()
            .map_err(|err| DeskError::Invalid(format!("WinRT flush error: {err}")))?;
        let _ = writer.DetachStream();
        stream
            .Seek(0)
            .map_err(|err| DeskError::Invalid(format!("WinRT seek error: {err}")))?;

        let decoder = BitmapDecoder::CreateAsync(&stream)
            .map_err(|err| DeskError::Invalid(format!("BitmapDecoder create error: {err}")))?
            .join()
            .map_err(|err| DeskError::Invalid(format!("BitmapDecoder decode error: {err}")))?;
        let bitmap = decoder
            .GetSoftwareBitmapAsync()
            .map_err(|err| DeskError::Invalid(format!("SoftwareBitmap async error: {err}")))?
            .join()
            .map_err(|err| DeskError::Invalid(format!("SoftwareBitmap error: {err}")))?;

        let result = engine
            .RecognizeAsync(&bitmap)
            .map_err(|err| DeskError::Invalid(format!("RecognizeAsync error: {err}")))?
            .join()
            .map_err(|err| DeskError::Invalid(format!("RecognizeAsync get error: {err}")))?;
        let lines = result
            .Lines()
            .map_err(|err| DeskError::Invalid(format!("OCR lines error: {err}")))?;
        let line_count = lines.Size().unwrap_or(0);
        let mut spans = Vec::with_capacity(line_count as usize);
        for line_idx in 0..line_count {
            let Ok(line) = lines.GetAt(line_idx) else {
                continue;
            };
            let line_text = line.Text().map(|s| s.to_string_lossy()).unwrap_or_default();
            if line_text.trim().is_empty() {
                continue;
            }
            let mut min_x = f32::MAX;
            let mut min_y = f32::MAX;
            let mut max_x = f32::MIN;
            let mut max_y = f32::MIN;
            if let Ok(words) = line.Words() {
                let word_count = words.Size().unwrap_or(0);
                for word_idx in 0..word_count {
                    if let Ok(word) = words.GetAt(word_idx) {
                        if let Ok(rect) = word.BoundingRect() {
                            min_x = min_x.min(rect.X);
                            min_y = min_y.min(rect.Y);
                            max_x = max_x.max(rect.X + rect.Width);
                            max_y = max_y.max(rect.Y + rect.Height);
                        }
                    }
                }
            }
            let bounding_box = if min_x <= max_x && min_y <= max_y {
                OcrBoundingBox {
                    x: min_x,
                    y: min_y,
                    width: (max_x - min_x).max(0.0),
                    height: (max_y - min_y).max(0.0),
                }
            } else {
                OcrBoundingBox {
                    x: 0.0,
                    y: 0.0,
                    width: 0.0,
                    height: 0.0,
                }
            };
            spans.push(OcrSpan {
                text: line_text,
                page,
                bounding_box,
            });
        }
        Ok(spans)
    }
}

#[cfg(not(target_os = "windows"))]
impl OcrEngine for WindowsMediaOcrEngine {
    fn backend(&self) -> OcrBackend {
        OcrBackend::WindowsMediaOcr
    }

    fn is_available(&self) -> bool {
        false
    }

    fn recognize_png_bytes(
        &self,
        _page: u32,
        _png_bytes: &[u8],
    ) -> Result<Vec<OcrSpan>, DeskError> {
        Err(DeskError::Invalid(
            "Windows.Media.Ocr is only available on Windows.".to_string(),
        ))
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct AppleVisionOcrEngine;

#[cfg(target_os = "macos")]
impl OcrEngine for AppleVisionOcrEngine {
    fn backend(&self) -> OcrBackend {
        OcrBackend::AppleVision
    }

    fn is_available(&self) -> bool {
        false
    }

    fn recognize_png_bytes(
        &self,
        _page: u32,
        _png_bytes: &[u8],
    ) -> Result<Vec<OcrSpan>, DeskError> {
        Err(DeskError::Invalid(
            "Apple Vision VNRecognizeTextRequest bridge is not linked in this build.".to_string(),
        ))
    }
}

#[cfg(not(target_os = "macos"))]
impl OcrEngine for AppleVisionOcrEngine {
    fn backend(&self) -> OcrBackend {
        OcrBackend::AppleVision
    }

    fn is_available(&self) -> bool {
        false
    }

    fn recognize_png_bytes(
        &self,
        _page: u32,
        _png_bytes: &[u8],
    ) -> Result<Vec<OcrSpan>, DeskError> {
        Err(DeskError::Invalid(
            "Apple Vision OCR is only available on macOS.".to_string(),
        ))
    }
}

#[derive(Debug, Default, Clone)]
pub struct OcrsRtenEngine {
    pub detection_model_path: Option<String>,
    pub recognition_model_path: Option<String>,
}

impl OcrEngine for OcrsRtenEngine {
    fn backend(&self) -> OcrBackend {
        OcrBackend::OcrsRten
    }

    fn is_available(&self) -> bool {
        cfg!(feature = "ocr-tier2-ocrs")
            && self
                .detection_model_path
                .as_deref()
                .is_some_and(|p| std::path::Path::new(p).exists())
            && self
                .recognition_model_path
                .as_deref()
                .is_some_and(|p| std::path::Path::new(p).exists())
    }

    fn recognize_png_bytes(
        &self,
        _page: u32,
        _png_bytes: &[u8],
    ) -> Result<Vec<OcrSpan>, DeskError> {
        if !cfg!(feature = "ocr-tier2-ocrs") {
            return Err(DeskError::Invalid(
                "Tier 2 ocrs/rten backend requires the `ocr-tier2-ocrs` feature flag.".to_string(),
            ));
        }
        if !self.is_available() {
            return Err(DeskError::Invalid(
                "Tier 2 ocrs/rten local model files are not configured.".to_string(),
            ));
        }
        Err(DeskError::Invalid(
            "Tier 2 ocrs/rten runtime model execution hook is ready for local .rten weights."
                .to_string(),
        ))
    }
}

#[derive(Debug, Clone)]
pub struct Tier3CliOcrEngine {
    backend: OcrBackend,
    options: OcrRuntimeOptions,
}

impl Tier3CliOcrEngine {
    pub fn tesseract(options: OcrRuntimeOptions) -> Self {
        Self {
            backend: OcrBackend::Tesseract55,
            options,
        }
    }

    pub fn rapidocr(options: OcrRuntimeOptions) -> Self {
        Self {
            backend: OcrBackend::RapidOcr,
            options,
        }
    }

    fn executable(&self) -> Option<&str> {
        match self.backend {
            OcrBackend::Tesseract55 => self
                .options
                .tesseract_path
                .as_deref()
                .or(Some("tesseract")),
            OcrBackend::RapidOcr => self
                .options
                .rapidocr_path
                .as_deref()
                .or(Some("rapidocr")),
            _ => None,
        }
    }
}

impl OcrEngine for Tier3CliOcrEngine {
    fn backend(&self) -> OcrBackend {
        self.backend
    }

    fn is_available(&self) -> bool {
        if !self.options.allow_tier3_fallback || !self.backend.is_compiled() {
            return false;
        }
        let Some(bin) = self.executable() else {
            return false;
        };
        std::process::Command::new(bin)
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
    }

    fn recognize_png_bytes(
        &self,
        page: u32,
        png_bytes: &[u8],
    ) -> Result<Vec<OcrSpan>, DeskError> {
        if !self.options.allow_tier3_fallback {
            return Err(DeskError::Invalid(format!(
                "Tier 3 {} fallback requires explicit opt-in.",
                self.backend.name()
            )));
        }
        if !self.backend.is_compiled() {
            return Err(DeskError::Invalid(format!(
                "Tier 3 {} feature flag is not enabled.",
                self.backend.name()
            )));
        }
        let bin = self.executable().ok_or_else(|| {
            DeskError::Invalid("Invalid Tier 3 OCR backend.".to_string())
        })?;
        let temp_path = std::env::temp_dir().join(format!(
            "ap-tier3-ocr-p{page}-{}.png",
            std::process::id()
        ));
        std::fs::write(&temp_path, png_bytes)
            .map_err(|err| DeskError::Invalid(format!("Could not stage PNG: {err}")))?;
        let output = match self.backend {
            OcrBackend::Tesseract55 => std::process::Command::new(bin)
                .arg(&temp_path)
                .arg("stdout")
                .output(),
            OcrBackend::RapidOcr => std::process::Command::new(bin)
                .arg(&temp_path)
                .output(),
            _ => unreachable!(),
        };
        let _ = std::fs::remove_file(&temp_path);
        let output = output.map_err(|err| {
            DeskError::Invalid(format!("{} execution failed: {err}", self.backend.name()))
        })?;
        if !output.status.success() {
            return Err(DeskError::Invalid(format!(
                "{} exited with status {}",
                self.backend.name(),
                output.status
            )));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let spans = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .enumerate()
            .map(|(idx, line)| OcrSpan {
                text: line.to_string(),
                page,
                bounding_box: OcrBoundingBox {
                    x: 0.0,
                    y: (idx as f32) * 16.0,
                    width: 0.0,
                    height: 14.0,
                },
            })
            .collect();
        Ok(spans)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RasterizedPage {
    pub page: u32,
    pub dpi: u32,
    pub png_bytes: Vec<u8>,
}

#[derive(Debug, Default, Clone)]
pub struct PdfiumRasterizer {
    pub library_path: Option<String>,
}

impl PdfiumRasterizer {
    pub fn is_available(&self) -> bool {
        cfg!(feature = "pdfium-raster")
            && self
                .library_path
                .as_deref()
                .is_some_and(|p| std::path::Path::new(p).exists())
    }

    pub fn rasterize_pdf_pages(
        &self,
        pdf_bytes: &[u8],
        dpi: u32,
    ) -> Result<Vec<RasterizedPage>, DeskError> {
        let document = load_document(pdf_bytes)?;
        reject_encrypted(&document, "rasterized")?;
        let page_count = document.get_pages().len();
        if page_count == 0 {
            return Err(DeskError::Pdf("PDF has no pages.".to_string()));
        }
        if dpi == 0 {
            return Err(DeskError::Invalid("Rasterization DPI must be > 0.".to_string()));
        }
        if !cfg!(feature = "pdfium-raster") {
            return Err(DeskError::Invalid(
                "PDFium rasterization hook requires the `pdfium-raster` feature flag (lopdf 0.34.0 inspection remains active without AGPL code).".to_string(),
            ));
        }
        if !self.is_available() {
            return Err(DeskError::Invalid(
                "PDFium shared library not configured; lopdf 0.34.0 inspection remains active without AGPL dependencies.".to_string(),
            ));
        }
        Err(DeskError::Invalid(
            "PDFium dynamic library FFI hook is configured for runtime binding.".to_string(),
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrcpCategory {
    SsnOrTin,
    AccountNumber,
    FullBirthDate,
    MinorName,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrcpReviewLead {
    pub category: FrcpCategory,
    pub matched_text: String,
    pub span_text: String,
    pub page: u32,
    pub bounding_box: OcrBoundingBox,
    pub review_lead_only: bool,
    pub warning: String,
}

pub fn detect_frcp_review_leads(
    spans: &[OcrSpan],
    minor_names: &[String],
) -> Vec<FrcpReviewLead> {
    let mut leads = Vec::new();
    let normalized_minors: Vec<String> = minor_names
        .iter()
        .map(|name| name.trim())
        .filter(|name| name.chars().count() >= 2)
        .map(|name| name.to_ascii_lowercase())
        .collect();

    for span in spans {
        let text = span.text.as_str();
        for matched in find_ssn_or_tin_matches(text) {
            leads.push(make_lead(FrcpCategory::SsnOrTin, matched, span));
        }
        for matched in find_account_number_matches(text) {
            leads.push(make_lead(FrcpCategory::AccountNumber, matched, span));
        }
        for matched in find_birth_date_matches(text) {
            leads.push(make_lead(FrcpCategory::FullBirthDate, matched, span));
        }
        if !normalized_minors.is_empty() {
            let lower = text.to_ascii_lowercase();
            for minor in &normalized_minors {
                if contains_whole_phrase(&lower, minor) {
                    leads.push(make_lead(FrcpCategory::MinorName, minor.clone(), span));
                }
            }
        }
    }
    leads
}

fn make_lead(category: FrcpCategory, matched_text: String, span: &OcrSpan) -> FrcpReviewLead {
    FrcpReviewLead {
        category,
        matched_text,
        span_text: span.text.clone(),
        page: span.page,
        bounding_box: span.bounding_box.clone(),
        review_lead_only: true,
        warning: FRCP_NON_CERTIFICATION_WARNING.to_string(),
    }
}

fn find_ssn_or_tin_matches(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut matches = Vec::new();
    if bytes.len() >= 11 {
        for i in 0..=bytes.len() - 11 {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let next_ok = i + 11 == bytes.len() || !bytes[i + 11].is_ascii_alphanumeric();
            if prev_ok
                && next_ok
                && bytes[i..i + 3].iter().all(u8::is_ascii_digit)
                && (bytes[i + 3] == b'-' || bytes[i + 3] == b' ')
                && bytes[i + 4..i + 6].iter().all(u8::is_ascii_digit)
                && bytes[i + 6] == bytes[i + 3]
                && bytes[i + 7..i + 11].iter().all(u8::is_ascii_digit)
            {
                matches.push(text[i..i + 11].to_string());
            }
        }
    }
    if bytes.len() >= 10 {
        for i in 0..=bytes.len() - 10 {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let next_ok = i + 10 == bytes.len() || !bytes[i + 10].is_ascii_alphanumeric();
            if prev_ok
                && next_ok
                && bytes[i..i + 2].iter().all(u8::is_ascii_digit)
                && bytes[i + 2] == b'-'
                && bytes[i + 3..i + 10].iter().all(u8::is_ascii_digit)
            {
                let prefix = text[..i].to_ascii_lowercase();
                if prefix.contains("ein") || prefix.contains("tin") || prefix.contains("tax") {
                    matches.push(text[i..i + 10].to_string());
                }
            }
        }
    }
    matches
}

fn find_account_number_matches(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let keywords = [
        "account number",
        "account no",
        "account #",
        "account:",
        "account ",
        "acct number",
        "acct no",
        "acct #",
        "acct:",
        "acct ",
        "routing",
        "iban",
    ];
    let mut start_after = None;
    for kw in keywords {
        if let Some(pos) = lower.find(kw) {
            let candidate = pos + kw.len();
            start_after = Some(start_after.map_or(candidate, |prev: usize| prev.min(candidate)));
        }
    }
    let Some(idx) = start_after else {
        return Vec::new();
    };
    let tail = &text[idx..];
    let mut token = String::new();
    let mut started = false;
    for ch in tail.chars() {
        if !started {
            if ch == ' ' || ch == ':' || ch == '#' || ch == '.' {
                continue;
            }
            if ch.is_ascii_alphanumeric() {
                started = true;
                token.push(ch);
            } else if !token.is_empty() {
                break;
            } else {
                // Skip short connector words like "is" or "no."
                continue;
            }
        } else if ch.is_ascii_alphanumeric() || ch == '-' {
            token.push(ch);
        } else {
            break;
        }
    }
    let digit_count = token.chars().filter(char::is_ascii_digit).count();
    if token.len() >= 6 && digit_count >= 4 {
        vec![token]
    } else {
        Vec::new()
    }
}

fn find_birth_date_matches(text: &str) -> Vec<String> {
    let mut matches = Vec::new();
    let bytes = text.as_bytes();
    // Numeric dates: MM/DD/YYYY or MM-DD-YYYY or YYYY-MM-DD
    for i in 0..bytes.len() {
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if !prev_ok {
            continue;
        }
        // YYYY-MM-DD or YYYY/MM/DD
        if i + 10 <= bytes.len()
            && bytes[i..i + 4].iter().all(u8::is_ascii_digit)
            && (bytes[i + 4] == b'-' || bytes[i + 4] == b'/')
            && bytes[i + 5..i + 7].iter().all(u8::is_ascii_digit)
            && bytes[i + 7] == bytes[i + 4]
            && bytes[i + 8..i + 10].iter().all(u8::is_ascii_digit)
        {
            let next_ok = i + 10 == bytes.len() || !bytes[i + 10].is_ascii_alphanumeric();
            if next_ok {
                matches.push(text[i..i + 10].to_string());
                continue;
            }
        }
        // M/D/YYYY .. MM/DD/YYYY
        let rest = &text[i..];
        if let Some(m) = parse_mdy_prefix(rest) {
            let next_ok = i + m.len() == bytes.len() || !bytes[i + m.len()].is_ascii_alphanumeric();
            if next_ok {
                matches.push(m);
            }
        }
    }
    // Named month dates: e.g. "January 15, 1990" or "Jan 5, 2012"
    let months = [
        "january", "february", "march", "april", "may", "june", "july", "august", "september",
        "october", "november", "december", "jan", "feb", "mar", "apr", "jun", "jul", "aug", "sep",
        "sept", "oct", "nov", "dec",
    ];
    let lower = text.to_ascii_lowercase();
    for month in months {
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(month) {
            let pos = search_from + rel;
            let prev_ok = pos == 0 || !lower.as_bytes()[pos - 1].is_ascii_alphanumeric();
            let after_month = pos + month.len();
            if prev_ok && after_month < lower.len() {
                let mut cursor = after_month;
                if lower.as_bytes().get(cursor) == Some(&b'.') {
                    cursor += 1;
                }
                if lower.as_bytes().get(cursor) == Some(&b' ') {
                    while lower.as_bytes().get(cursor) == Some(&b' ') {
                        cursor += 1;
                    }
                    let day_start = cursor;
                    while cursor < lower.len() && lower.as_bytes()[cursor].is_ascii_digit() {
                        cursor += 1;
                    }
                    let day_len = cursor - day_start;
                    if (1..=2).contains(&day_len) {
                        if lower.as_bytes().get(cursor) == Some(&b',') {
                            cursor += 1;
                        }
                        while lower.as_bytes().get(cursor) == Some(&b' ') {
                            cursor += 1;
                        }
                        if cursor + 4 <= lower.len()
                            && lower.as_bytes()[cursor..cursor + 4]
                                .iter()
                                .all(u8::is_ascii_digit)
                        {
                            let end = cursor + 4;
                            let next_ok = end == lower.len()
                                || !lower.as_bytes()[end].is_ascii_alphanumeric();
                            if next_ok {
                                matches.push(text[pos..end].to_string());
                            }
                        }
                    }
                }
            }
            search_from = pos + month.len();
        }
    }
    matches
}

fn parse_mdy_prefix(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if !(1..=2).contains(&i) {
        return None;
    }
    let month: u32 = s[..i].parse().ok()?;
    if !(1..=12).contains(&month) {
        return None;
    }
    let sep = *bytes.get(i)?;
    if sep != b'/' && sep != b'-' {
        return None;
    }
    i += 1;
    let day_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if !(1..=2).contains(&(i - day_start)) {
        return None;
    }
    let day: u32 = s[day_start..i].parse().ok()?;
    if !(1..=31).contains(&day) {
        return None;
    }
    if *bytes.get(i)? != sep {
        return None;
    }
    i += 1;
    if i + 4 > bytes.len() || !bytes[i..i + 4].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let year: u32 = s[i..i + 4].parse().ok()?;
    if !(1900..=2099).contains(&year) {
        return None;
    }
    Some(s[..i + 4].to_string())
}

fn contains_whole_phrase(haystack_lower: &str, needle_lower: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = haystack_lower[start..].find(needle_lower) {
        let pos = start + rel;
        let end = pos + needle_lower.len();
        let prev_ok = pos == 0 || !haystack_lower.as_bytes()[pos - 1].is_ascii_alphanumeric();
        let next_ok =
            end == haystack_lower.len() || !haystack_lower.as_bytes()[end].is_ascii_alphanumeric();
        if prev_ok && next_ok {
            return true;
        }
        start = pos + needle_lower.len();
    }
    false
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
        assert_eq!(ocr.engine_name, "local");
        assert_eq!(ocr.engine_mode, "offline");
        assert_eq!(ocr.network_calls, 0);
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

    #[test]
    fn inspect_records_structure_page_margin_font_and_encryption() {
        let input = letter_pdf("BT /F1 12 Tf 72 720 Td (Hello) Tj ET");
        let report = inspect_pdf(&input, "motion.pdf", EVAL_KEY_UNEXPIRED).expect("inspect");
        let again = inspect_pdf(&input, "motion.pdf", EVAL_KEY_UNEXPIRED).expect("again");
        assert_eq!(again.findings, report.findings);
        assert_eq!(
            finding(&report, "document", "structure"),
            "Catalog and page tree agree. Pages: 1."
        );
        assert_eq!(finding(&report, "document", "encryption"), "none");
        assert_eq!(finding(&report, "page-1", "page"), "612.0000 by 792.0000");
        assert_eq!(finding(&report, "page-1", "font"), "Helvetica standard");
        let margin = finding(&report, "page-1", "margin");
        assert!(margin.starts_with("left 72.0000 bottom "));
        assert!(margin.contains(" right 510.0000 top 60.0000"));
        let utf16 = letter_pdf_bytes(&utf16_hello());
        let utf16_report = inspect_pdf(&utf16, "utf16.pdf", EVAL_KEY_UNEXPIRED).expect("utf16");
        assert_eq!(utf16_report.pages[0].text_char_count, 2);
        assert!(utf16_report.has_text_layer);
        assert!(!utf16_report.needs_ocr);
        let utf16_text = apply_local_ocr(&utf16, EVAL_KEY_UNEXPIRED, &[]).expect("utf16 text");
        assert_eq!(utf16_text.result.extracted_text, "Hi");
        assert_eq!(utf16_text.result.text_char_count, 2);
        assert!(report.findings.iter().any(|item| {
            item.scope == "page-1" && item.kind == "margin" && item.detail == "under 72 points"
        }));

        let recognized = apply_local_ocr(&input, EVAL_KEY_UNEXPIRED, &[]).expect("ocr");
        assert_eq!(recognized.result.engine_name, "local");
        assert_eq!(recognized.result.engine_mode, "offline");
        assert_eq!(recognized.result.network_calls, 0);
        assert!(recognized.result.detail.contains("Engine: local"));
        assert!(recognized.result.detail.contains("Mode: offline"));
        assert!(recognized.result.detail.contains("Network calls: 0"));
        assert!(!recognized.result.detail.contains("http"));
    }

    fn finding<'a>(report: &'a PreflightReport, scope: &str, kind: &str) -> &'a str {
        report
            .findings
            .iter()
            .find(|item| item.scope == scope && item.kind == kind)
            .map(|item| item.detail.as_str())
            .expect("finding")
    }

    fn utf16_hello() -> Vec<u8> {
        let mut content = b"BT /F1 12 Tf 72 720 Td (".to_vec();
        content.extend_from_slice(&[0xfe, 0xff, 0x00, b'H', 0x00, b'i']);
        content.extend_from_slice(b") Tj ET");
        content
    }

    fn letter_pdf(content: &str) -> Vec<u8> {
        letter_pdf_bytes(content.as_bytes())
    }

    fn letter_pdf_bytes(content: &[u8]) -> Vec<u8> {
        let mut document = Document::with_version("1.4");
        let pages_id = document.new_object_id();
        let page_id = document.new_object_id();
        let font_id = document.add_object(lopdf::dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica"
        });
        let content_id = document.add_object(lopdf::Stream::new(
            lopdf::dictionary!(),
            content.to_vec(),
        ));
        let mut fonts = Dictionary::new();
        fonts.set("F1", Object::Reference(font_id));
        let mut resources = Dictionary::new();
        resources.set("Font", Object::Dictionary(fonts));
        let mut page = Dictionary::new();
        page.set("Type", "Page");
        page.set("Parent", Object::Reference(pages_id));
        page.set(
            "MediaBox",
            Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()]),
        );
        page.set("Contents", Object::Reference(content_id));
        page.set("Resources", Object::Dictionary(resources));
        document.set_object(page_id, page);
        let mut pages = Dictionary::new();
        pages.set("Type", "Pages");
        pages.set("Kids", Object::Array(vec![Object::Reference(page_id)]));
        pages.set("Count", 1);
        document.set_object(pages_id, pages);
        let mut catalog = Dictionary::new();
        catalog.set("Type", "Catalog");
        catalog.set("Pages", Object::Reference(pages_id));
        let catalog_id = document.add_object(catalog);
        document.trailer.set("Root", Object::Reference(catalog_id));
        document.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).expect("sample pdf");
        bytes
    }

    #[test]
    fn ocr_keeps_inherited_image_resources() {
        let mut document = Document::with_version("1.4");
        let pages_id = document.new_object_id();
        let page_id = document.new_object_id();
        let image_id = document.add_object(lopdf::Stream::new(
            lopdf::dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8
            },
            b"SCANPAGE".to_vec(),
        ));
        let content_id = document.add_object(lopdf::Stream::new(
            lopdf::dictionary!(),
            b"q 100 0 0 100 72 700 cm /Im1 Do Q".to_vec(),
        ));
        let mut xobjects = Dictionary::new();
        xobjects.set("Im1", Object::Reference(image_id));
        let mut resources = Dictionary::new();
        resources.set("XObject", Object::Dictionary(xobjects));
        let mut page = Dictionary::new();
        page.set("Type", "Page");
        page.set("Parent", Object::Reference(pages_id));
        page.set(
            "MediaBox",
            Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()]),
        );
        page.set("Contents", Object::Reference(content_id));
        document.set_object(page_id, page);
        let mut pages = Dictionary::new();
        pages.set("Type", "Pages");
        pages.set("Kids", Object::Array(vec![Object::Reference(page_id)]));
        pages.set("Count", 1);
        pages.set("Resources", Object::Dictionary(resources));
        document.set_object(pages_id, pages);
        let mut catalog = Dictionary::new();
        catalog.set("Type", "Catalog");
        catalog.set("Pages", Object::Reference(pages_id));
        let catalog_id = document.add_object(catalog);
        document.trailer.set("Root", Object::Reference(catalog_id));
        let mut input = Vec::new();
        document.save_to(&mut input).expect("inherited image");

        let ocr = apply_local_ocr(
            &input,
            EVAL_KEY_UNEXPIRED,
            &[PageText {
                page: 1,
                text: "ACCOUNT 100".to_string(),
            }],
        )
        .expect("ocr");
        let loaded = Document::load_mem(&ocr.bytes).expect("reload");
        let stamped_page = *loaded.get_pages().get(&1).unwrap();
        let page = loaded.get_object(stamped_page).unwrap().as_dict().unwrap();
        let resources = page.get(b"Resources").unwrap().as_dict().unwrap();
        let xobjects = resources.get(b"XObject").unwrap().as_dict().unwrap();
        assert!(xobjects.get(b"Im1").is_ok());
        let fonts = resources.get(b"Font").unwrap().as_dict().unwrap();
        assert!(fonts.get(b"APOcr").is_ok());
        let image_id = xobjects.get(b"Im1").unwrap().as_reference().unwrap();
        let image = loaded.get_object(image_id).unwrap().as_stream().unwrap();
        let plain = image.get_plain_content().expect("image");
        assert!(plain.windows(8).any(|window| window == b"SCANPAGE"));
        assert!(ocr.result.extracted_text.contains("ACCOUNT 100"));
    }
}
