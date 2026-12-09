//! True PDF redaction and the Ed25519 verification certificate.
//!
//! Redaction removes text runs and image draws that intersect a box, deletes the image objects,
//! and paints black rectangles. The black mark is drawn after the operators are removed.
//! The page is read again and rejected when target text still intersects a box.
//! The certificate signs the input hash, output hash, seat, reason,
//! and boxes with the desk attestation key. That key is not the license key.
//! A certificate detects a change to the signed payload or the redacted file hash.
//! The signing seed is compiled into this program so the check stays offline and repeatable.
//! Form XObjects and inline images on a page with boxes are refused.
//! Author: Alan Woodyard.

use std::collections::BTreeMap;

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier};
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId};
use serde::{Deserialize, Serialize};

use crate::licensing;
use crate::pdf_engine::{self, XObjectKind};

use super::{ActorRole, AuditEntry, DeskError, ProcessingMode};

const DESK_ATTESTATION_SEED: [u8; 32] = *b"AP-DESK-ATTEST-v1.0.1-WOODYARD!!";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RedactionBox {
    pub page: u32,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RedactionSpec {
    pub boxes: Vec<RedactionBox>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationResult {
    pub shape_ok: bool,
    pub signature_checked: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttestationPayload {
    pub algorithm: String,
    pub seat: String,
    pub input_sha256: String,
    pub output_sha256: String,
    pub redaction_count: u32,
    pub box_pages: Vec<u32>,
    pub reason: String,
    pub boxes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedAttestation {
    pub payload: AttestationPayload,
    pub signature_hex: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RedactionJob {
    pub seat: String,
    pub spec: RedactionSpec,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactedPdf {
    pub bytes: Vec<u8>,
    pub attestation: SignedAttestation,
}

#[derive(Clone)]
struct TextState {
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

#[derive(Clone)]
struct GraphicsState {
    ctm: [f32; 6],
    text: TextState,
}

struct PagePlan {
    content: Vec<u8>,
    images_to_delete: Vec<ObjectId>,
}

pub fn authorize_redaction(
    spec: RedactionSpec,
    license_key: &str,
) -> Result<RedactionJob, DeskError> {
    let entitlement = super::require_module(license_key, licensing::MODULE_REDACTION_CERT)?;
    let spec = normalize_spec(spec)?;
    Ok(RedactionJob {
        seat: entitlement.claims.seat,
        spec,
    })
}

pub fn attestation_payload(
    job: &RedactionJob,
    input_sha256: &str,
    output_sha256: &str,
) -> Result<AttestationPayload, DeskError> {
    super::require_sha256(input_sha256)?;
    super::require_sha256(output_sha256)?;
    let boxes = sorted_boxes(&job.spec.boxes);
    Ok(AttestationPayload {
        algorithm: "Ed25519".to_string(),
        seat: job.seat.clone(),
        input_sha256: input_sha256.to_string(),
        output_sha256: output_sha256.to_string(),
        redaction_count: u32::try_from(boxes.len()).unwrap_or(u32::MAX),
        box_pages: boxes.iter().map(|item| item.page).collect(),
        reason: job.spec.reason.clone(),
        boxes: boxes.iter().map(format_box).collect(),
    })
}

pub fn canonical_attestation(payload: &AttestationPayload) -> Vec<u8> {
    let mut body = String::new();
    push_line(&mut body, "algorithm", &payload.algorithm);
    push_line(&mut body, "seat", &payload.seat);
    push_line(&mut body, "input_sha256", &payload.input_sha256);
    push_line(&mut body, "output_sha256", &payload.output_sha256);
    push_line(
        &mut body,
        "redaction_count",
        &payload.redaction_count.to_string(),
    );
    push_line(&mut body, "reason", &payload.reason);
    for item in &payload.boxes {
        push_line(&mut body, "box", item);
    }
    body.into_bytes()
}

pub fn attestation_public_key() -> [u8; 32] {
    desk_signing_key().verifying_key().to_bytes()
}

pub fn sign_attestation(payload: &AttestationPayload) -> Result<SignedAttestation, DeskError> {
    let shape = review_attestation(payload);
    if !shape.shape_ok {
        return Err(DeskError::Invalid(shape.detail));
    }
    let message = canonical_attestation(payload);
    let signature = desk_signing_key().sign(&message);
    Ok(SignedAttestation {
        payload: payload.clone(),
        signature_hex: encode_hex(&signature.to_bytes()),
    })
}

/// Check the attestation fields. This function does not verify signature bytes.
pub fn review_attestation(payload: &AttestationPayload) -> VerificationResult {
    let shape_ok = payload.algorithm == "Ed25519"
        && !payload.seat.is_empty()
        && sha_ok(&payload.input_sha256)
        && sha_ok(&payload.output_sha256)
        && !payload.reason.is_empty()
        && payload.redaction_count == u32::try_from(payload.box_pages.len()).unwrap_or(u32::MAX)
        && payload.boxes.len() == payload.box_pages.len();
    if shape_ok {
        VerificationResult {
            shape_ok: true,
            signature_checked: false,
            detail: "Attestation fields are present.".to_string(),
        }
    } else {
        VerificationResult {
            shape_ok: false,
            signature_checked: false,
            detail: "Attestation fields are incomplete.".to_string(),
        }
    }
}

pub fn verify_attestation(payload: &AttestationPayload, signature_hex: &str) -> VerificationResult {
    let shape = review_attestation(payload);
    if !shape.shape_ok {
        return shape;
    }
    let Some(signature) = decode_hex_64(signature_hex) else {
        return VerificationResult {
            shape_ok: true,
            signature_checked: false,
            detail: "Attestation signature is not 64 bytes.".to_string(),
        };
    };
    let message = canonical_attestation(payload);
    if verify_bytes(&message, &signature) {
        VerificationResult {
            shape_ok: true,
            signature_checked: true,
            detail: "Signature matches.".to_string(),
        }
    } else {
        VerificationResult {
            shape_ok: true,
            signature_checked: true,
            detail: "Signature does not match.".to_string(),
        }
    }
}

pub fn redact_pdf_bytes(
    input: &[u8],
    license_key: &str,
    spec: RedactionSpec,
) -> Result<RedactedPdf, DeskError> {
    let job = authorize_redaction(spec, license_key)?;
    let input_sha256 = super::checked_sha256(input)?;
    let mut document = pdf_engine::load_pdf_bytes(input).map_err(DeskError::Pdf)?;
    if document.trailer.has(b"Encrypt") {
        return Err(DeskError::Pdf(
            "Encrypted PDFs are not redacted.".to_string(),
        ));
    }
    let pages = document.get_pages();
    if pages.is_empty() {
        return Err(DeskError::Pdf("PDF has no pages.".to_string()));
    }
    let page_count = u32::try_from(pages.len()).unwrap_or(u32::MAX);
    if job
        .spec
        .boxes
        .iter()
        .any(|item| item.page < 1 || item.page > page_count)
    {
        return Err(DeskError::Invalid(
            "Redaction page is outside the document.".to_string(),
        ));
    }

    let boxes = sorted_boxes(&job.spec.boxes);
    let mut plans = Vec::new();
    for (page_number, page_id) in &pages {
        let page_boxes = boxes
            .iter()
            .filter(|item| item.page == *page_number)
            .cloned()
            .collect::<Vec<_>>();
        if page_boxes.is_empty() {
            continue;
        }
        let plan = plan_page(&document, *page_id, &page_boxes)?;
        let hits = text_inside_boxes(&plan.content, &page_boxes)?;
        if !hits.is_empty() {
            return Err(DeskError::Pdf(
                "Residual text remains in a redaction region.".to_string(),
            ));
        }
        plans.push((*page_id, plan));
    }
    let mut images = Vec::new();
    for (page_id, plan) in plans {
        install_content(&mut document, page_id, plan.content)?;
        images.extend(plan.images_to_delete);
    }
    images.sort_unstable();
    images.dedup();
    for id in images {
        if reference_count(&document, id) != 1 {
            return Err(DeskError::Pdf(
                "Shared image XObjects are not redacted.".to_string(),
            ));
        }
        document.delete_object(id);
    }
    pdf_engine::recompute_max_id(&mut document);
    let bytes = pdf_engine::save_pdf_bytes(&mut document)
        .map_err(|err| DeskError::Pdf(format!("Could not write the PDF: {err}")))?;
    let output_sha256 = super::checked_sha256(&bytes)?;
    let payload = attestation_payload(&job, &input_sha256, &output_sha256)?;
    let attestation = sign_attestation(&payload)?;
    Ok(RedactedPdf { bytes, attestation })
}

pub fn certificate_pdf(attestation: &SignedAttestation) -> Result<Vec<u8>, DeskError> {
    let check = verify_attestation(&attestation.payload, &attestation.signature_hex);
    if check.detail != "Signature matches." {
        return Err(DeskError::Invalid(
            "Certificate needs a matching signature.".to_string(),
        ));
    }
    let message = canonical_attestation(&attestation.payload);
    let mut document = Document::with_version("1.4");
    let pages_id = document.new_object_id();
    let page_id = document.new_object_id();
    let font_id = document.add_object(lopdf::dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica"
    });
    let content = certificate_stream(&message, &attestation.signature_hex);
    let content_id = document.add_object(lopdf::Stream::new(Dictionary::new(), content));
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

    let mut attest = Dictionary::new();
    attest.set("PayloadHex", Object::string_literal(encode_hex(&message)));
    attest.set(
        "SignatureHex",
        Object::string_literal(attestation.signature_hex.as_str()),
    );
    attest.set(
        "PublicKeyHex",
        Object::string_literal(encode_hex(&attestation_public_key())),
    );
    let mut catalog = Dictionary::new();
    catalog.set("Type", "Catalog");
    catalog.set("Pages", Object::Reference(pages_id));
    catalog.set("APAttest", Object::Dictionary(attest));
    let catalog_id = document.add_object(catalog);
    document.trailer.set("Root", Object::Reference(catalog_id));
    pdf_engine::save_pdf_bytes(&mut document)
        .map_err(|err| DeskError::Pdf(format!("Could not write the PDF: {err}")))
}

pub fn verify_certificate_pdf(
    cert_bytes: &[u8],
    redacted_bytes: &[u8],
) -> Result<VerificationResult, DeskError> {
    let document = pdf_engine::load_pdf_bytes(cert_bytes).map_err(DeskError::Pdf)?;
    let attest = attest_dict(&document)?;
    let Some(payload_hex) = dict_text(attest, b"PayloadHex") else {
        return Ok(incomplete());
    };
    let Some(signature_hex) = dict_text(attest, b"SignatureHex") else {
        return Ok(incomplete());
    };
    let Some(public_key_hex) = dict_text(attest, b"PublicKeyHex") else {
        return Ok(incomplete());
    };
    if public_key_hex != encode_hex(&attestation_public_key()) {
        return Ok(VerificationResult {
            shape_ok: false,
            signature_checked: false,
            detail: "Certificate key does not match the desk attestation key.".to_string(),
        });
    }
    let Some(payload_bytes) = decode_hex(&payload_hex) else {
        return Ok(incomplete());
    };
    let Some(payload) = parse_attestation(&payload_bytes) else {
        return Ok(incomplete());
    };
    if canonical_attestation(&payload) != payload_bytes {
        return Ok(incomplete());
    }
    let review = verify_attestation(&payload, &signature_hex);
    if review.detail != "Signature matches." {
        return Ok(review);
    }
    let output_sha256 = super::checked_sha256(redacted_bytes)?;
    if payload.output_sha256 != output_sha256 {
        return Ok(VerificationResult {
            shape_ok: false,
            signature_checked: true,
            detail: "Redacted file hash does not match the certificate.".to_string(),
        });
    }
    Ok(review)
}

pub fn audit_for_redaction(
    attestation: &SignedAttestation,
    actor_id: &str,
    role: ActorRole,
    matter_id: &str,
    mode: ProcessingMode,
) -> Result<AuditEntry, DeskError> {
    super::make_audit_entry(
        actor_id,
        role,
        matter_id,
        &attestation.payload.input_sha256,
        &attestation.payload.output_sha256,
        mode,
    )
}

pub fn format_box(item: &RedactionBox) -> String {
    format!(
        "{}:{:.4}:{:.4}:{:.4}:{:.4}",
        item.page, item.x, item.y, item.width, item.height
    )
}

/// Text runs whose bounds intersect a redaction box.
///
/// The check reads content-stream operators. A painted rectangle does not hide a text run.
pub fn text_inside_boxes(content: &[u8], boxes: &[RedactionBox]) -> Result<Vec<String>, DeskError> {
    if content.is_empty() || boxes.is_empty() {
        return Ok(Vec::new());
    }
    let operations = Content::decode(content)
        .map_err(|err| DeskError::Pdf(format!("Could not read page content: {err}")))?
        .operations;
    if !graphics_balanced(&operations) {
        return Err(DeskError::Pdf(
            "Page content graphics state is not balanced.".to_string(),
        ));
    }
    let mut state = GraphicsState::identity();
    let mut stack = Vec::new();
    let mut hits = Vec::new();
    for operation in &operations {
        match operation.operator.as_str() {
            "q" => stack.push(state.clone()),
            "Q" => {
                state = stack.pop().ok_or_else(|| {
                    DeskError::Pdf("Page content graphics state is not balanced.".to_string())
                })?;
            }
            "cm" => {
                let nums = require_numbers(operation, 6)?;
                state.ctm = concat_cm(
                    [nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]],
                    state.ctm,
                );
            }
            "BT" => {
                state.text.x = 0.0;
                state.text.y = 0.0;
                state.text.line_x = 0.0;
                state.text.line_y = 0.0;
                state.text.scale_x = 1.0;
                state.text.scale_y = 1.0;
                state.text.rotated = false;
            }
            "Tm" => {
                let nums = require_numbers(operation, 6)?;
                apply_tm(
                    &mut state.text,
                    nums[0],
                    nums[1],
                    nums[2],
                    nums[3],
                    nums[4],
                    nums[5],
                );
            }
            "Td" => {
                let nums = require_numbers(operation, 2)?;
                apply_td(&mut state.text, nums[0], nums[1]);
            }
            "TD" => {
                let nums = require_numbers(operation, 2)?;
                state.text.leading = -nums[1];
                apply_td(&mut state.text, nums[0], nums[1]);
            }
            "T*" => apply_t_star(&mut state.text),
            "Tf" => {
                let size = operation
                    .operands
                    .get(1)
                    .and_then(number)
                    .ok_or_else(text_operator_error)?;
                state.text.font_size = size;
            }
            "Tc" => {
                let nums = require_numbers(operation, 1)?;
                state.text.char_spacing = nums[0];
            }
            "Tw" => {
                let nums = require_numbers(operation, 1)?;
                state.text.word_spacing = nums[0];
            }
            "Tz" => {
                let nums = require_numbers(operation, 1)?;
                state.text.scale_percent = nums[0];
            }
            "TL" => {
                let nums = require_numbers(operation, 1)?;
                state.text.leading = nums[0];
            }
            "Tj" | "TJ" | "'" | "\"" => {
                let (hit, label) = text_run(operation, &mut state, boxes)?;
                if hit && !label.is_empty() {
                    hits.push(label);
                }
            }
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err(DeskError::Pdf(
            "Page content graphics state is not balanced.".to_string(),
        ));
    }
    Ok(hits)
}

fn plan_page(
    document: &Document,
    page_id: ObjectId,
    boxes: &[RedactionBox],
) -> Result<PagePlan, DeskError> {
    let bytes = pdf_engine::plain_page_content(document, page_id).map_err(DeskError::Pdf)?;
    let operations = if bytes.is_empty() {
        Vec::new()
    } else {
        Content::decode(&bytes)
            .map_err(|err| DeskError::Pdf(format!("Could not read page content: {err}")))?
            .operations
    };
    if !graphics_balanced(&operations) {
        return Err(DeskError::Pdf(
            "Page content graphics state is not balanced.".to_string(),
        ));
    }
    let (kept, images) = filter_operations(document, page_id, &operations, boxes)?;
    let encoded = if kept.is_empty() {
        Vec::new()
    } else {
        Content { operations: kept }
            .encode()
            .map_err(|err| DeskError::Pdf(format!("Could not write page content: {err}")))?
    };
    Ok(PagePlan {
        content: wrap_black_boxes(&encoded, boxes),
        images_to_delete: images,
    })
}

fn filter_operations(
    document: &Document,
    page_id: ObjectId,
    operations: &[Operation],
    boxes: &[RedactionBox],
) -> Result<(Vec<Operation>, Vec<ObjectId>), DeskError> {
    let mut state = GraphicsState::identity();
    let mut stack = Vec::new();
    let mut kept = Vec::new();
    let mut images: BTreeMap<ObjectId, (bool, bool)> = BTreeMap::new();
    for operation in operations {
        match operation.operator.as_str() {
            "q" => {
                stack.push(state.clone());
                kept.push(operation.clone());
            }
            "Q" => {
                state = stack.pop().ok_or_else(|| {
                    DeskError::Pdf("Page content graphics state is not balanced.".to_string())
                })?;
                kept.push(operation.clone());
            }
            "cm" => {
                let nums = require_numbers(operation, 6)?;
                state.ctm = concat_cm(
                    [nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]],
                    state.ctm,
                );
                kept.push(operation.clone());
            }
            "BT" => {
                state.text.x = 0.0;
                state.text.y = 0.0;
                state.text.line_x = 0.0;
                state.text.line_y = 0.0;
                state.text.scale_x = 1.0;
                state.text.scale_y = 1.0;
                state.text.rotated = false;
                kept.push(operation.clone());
            }
            "ET" => kept.push(operation.clone()),
            "Tm" => {
                let nums = require_numbers(operation, 6)?;
                apply_tm(
                    &mut state.text,
                    nums[0],
                    nums[1],
                    nums[2],
                    nums[3],
                    nums[4],
                    nums[5],
                );
                kept.push(operation.clone());
            }
            "Td" => {
                let nums = require_numbers(operation, 2)?;
                apply_td(&mut state.text, nums[0], nums[1]);
                kept.push(operation.clone());
            }
            "TD" => {
                let nums = require_numbers(operation, 2)?;
                state.text.leading = -nums[1];
                apply_td(&mut state.text, nums[0], nums[1]);
                kept.push(operation.clone());
            }
            "T*" => {
                apply_t_star(&mut state.text);
                kept.push(operation.clone());
            }
            "Tf" => {
                let size = operation
                    .operands
                    .get(1)
                    .and_then(number)
                    .ok_or_else(|| text_operator_error())?;
                state.text.font_size = size;
                kept.push(operation.clone());
            }
            "Tc" => {
                let nums = require_numbers(operation, 1)?;
                state.text.char_spacing = nums[0];
                kept.push(operation.clone());
            }
            "Tw" => {
                let nums = require_numbers(operation, 1)?;
                state.text.word_spacing = nums[0];
                kept.push(operation.clone());
            }
            "Tz" => {
                let nums = require_numbers(operation, 1)?;
                state.text.scale_percent = nums[0];
                kept.push(operation.clone());
            }
            "TL" => {
                let nums = require_numbers(operation, 1)?;
                state.text.leading = nums[0];
                kept.push(operation.clone());
            }
            "Tj" | "TJ" | "'" | "\"" => {
                if show_text(operation, &mut state, boxes)? {
                    kept.push(operation.clone());
                }
            }
            "Do" => {
                if show_xobject(document, page_id, operation, &state, boxes, &mut images)? {
                    kept.push(operation.clone());
                }
            }
            "BI" => {
                return Err(DeskError::Pdf(
                    "Inline images are not redacted.".to_string(),
                ));
            }
            _ => kept.push(operation.clone()),
        }
    }
    if !stack.is_empty() {
        return Err(DeskError::Pdf(
            "Page content graphics state is not balanced.".to_string(),
        ));
    }
    let mut delete_ids = Vec::new();
    for (id, (kept_draw, removed_draw)) in images {
        if removed_draw && kept_draw {
            return Err(DeskError::Pdf(
                "An image is drawn both inside and outside a redaction box.".to_string(),
            ));
        }
        if removed_draw {
            delete_ids.push(id);
        }
    }
    Ok((kept, delete_ids))
}

fn show_text(
    operation: &Operation,
    state: &mut GraphicsState,
    boxes: &[RedactionBox],
) -> Result<bool, DeskError> {
    let (hit, _) = text_run(operation, state, boxes)?;
    Ok(!hit)
}

fn text_run(
    operation: &Operation,
    state: &mut GraphicsState,
    boxes: &[RedactionBox],
) -> Result<(bool, String), DeskError> {
    let (bytes, adjustments) = shown_bytes(operation, &mut state.text)?;
    let raw = run_raw(&state.text, &bytes, adjustments);
    let hit = run_hits(state, raw, boxes);
    state.text.x += state.text.scale_x * raw;
    Ok((hit, String::from_utf8_lossy(&bytes).into_owned()))
}

fn shown_bytes(operation: &Operation, text: &mut TextState) -> Result<(Vec<u8>, f32), DeskError> {
    match operation.operator.as_str() {
        "Tj" => {
            let bytes = operation
                .operands
                .first()
                .and_then(string_bytes)
                .ok_or_else(text_operator_error)?
                .to_vec();
            Ok((bytes, 0.0))
        }
        "'" => {
            apply_t_star(text);
            let bytes = operation
                .operands
                .first()
                .and_then(string_bytes)
                .ok_or_else(text_operator_error)?
                .to_vec();
            Ok((bytes, 0.0))
        }
        "\"" => {
            let word = operation
                .operands
                .first()
                .and_then(number)
                .ok_or_else(text_operator_error)?;
            let char_spacing = operation
                .operands
                .get(1)
                .and_then(number)
                .ok_or_else(text_operator_error)?;
            text.word_spacing = word;
            text.char_spacing = char_spacing;
            apply_t_star(text);
            let bytes = operation
                .operands
                .get(2)
                .and_then(string_bytes)
                .ok_or_else(text_operator_error)?
                .to_vec();
            Ok((bytes, 0.0))
        }
        "TJ" => {
            let items = match operation.operands.first() {
                Some(Object::Array(items)) => items,
                _ => return Err(text_operator_error()),
            };
            let mut bytes = Vec::new();
            let mut adjustments = 0.0;
            for item in items {
                if let Some(shown) = string_bytes(item) {
                    bytes.extend_from_slice(shown);
                } else if let Some(value) = number(item) {
                    adjustments += -value / 1000.0 * text.font_size;
                } else {
                    return Err(text_operator_error());
                }
            }
            Ok((bytes, adjustments))
        }
        _ => Err(text_operator_error()),
    }
}

fn show_xobject(
    document: &Document,
    page_id: ObjectId,
    operation: &Operation,
    state: &GraphicsState,
    boxes: &[RedactionBox],
    images: &mut BTreeMap<ObjectId, (bool, bool)>,
) -> Result<bool, DeskError> {
    let name = operation
        .operands
        .first()
        .and_then(name_text)
        .ok_or_else(|| {
            DeskError::Pdf("Page content has an XObject that cannot be read.".to_string())
        })?;
    let hit = image_hits(&state.ctm, boxes);
    match pdf_engine::xobject_kind(document, page_id, &name) {
        XObjectKind::Form(_) => Err(DeskError::Pdf(
            "Form XObjects are not redacted.".to_string(),
        )),
        XObjectKind::Image(id) => {
            let entry = images.entry(id).or_insert((false, false));
            if hit {
                entry.1 = true;
            } else {
                entry.0 = true;
            }
            Ok(!hit)
        }
        XObjectKind::Missing | XObjectKind::NotIndirect if hit => Err(DeskError::Pdf(format!(
            "XObject {name} cannot be removed from the file."
        ))),
        XObjectKind::Other(_) if hit => {
            Err(DeskError::Pdf(format!("XObject {name} is not an image.")))
        }
        _ => Ok(true),
    }
}

fn install_content(
    document: &mut Document,
    page_id: ObjectId,
    bytes: Vec<u8>,
) -> Result<(), DeskError> {
    let ids = document.get_page_contents(page_id);
    if ids.is_empty() {
        let id = document.add_object(lopdf::Stream::new(Dictionary::new(), bytes));
        let page = document
            .get_object_mut(page_id)
            .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
        let dict = page
            .as_dict_mut()
            .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
        dict.set("Contents", Object::Reference(id));
        return Ok(());
    }
    for id in &ids {
        if reference_count(document, *id) != 1 {
            return Err(DeskError::Pdf(
                "Shared content streams are not redacted.".to_string(),
            ));
        }
    }
    let primary = ids[0];
    match document.get_object_mut(primary) {
        Ok(Object::Stream(stream)) => stream.set_plain_content(bytes),
        _ => {
            return Err(DeskError::Pdf("Page content is not a stream.".to_string()));
        }
    }
    let page = document
        .get_object_mut(page_id)
        .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
    let dict = page
        .as_dict_mut()
        .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
    dict.set("Contents", Object::Reference(primary));
    for id in ids.into_iter().skip(1) {
        document.delete_object(id);
    }
    Ok(())
}

fn wrap_black_boxes(encoded: &[u8], boxes: &[RedactionBox]) -> Vec<u8> {
    let mut out = Vec::new();
    if !encoded.is_empty() {
        out.extend_from_slice(b"q\n");
        out.extend_from_slice(encoded);
        if !encoded.ends_with(b"\n") {
            out.push(b'\n');
        }
        out.extend_from_slice(b"Q\n");
    }
    for item in boxes {
        let block = format!(
            "q\n0 0 0 rg\n{:.4} {:.4} {:.4} {:.4} re\nf\nQ\n",
            item.x, item.y, item.width, item.height
        );
        out.extend(block.into_bytes());
    }
    out
}

fn certificate_stream(message: &[u8], signature_hex: &str) -> Vec<u8> {
    let text = String::from_utf8_lossy(message);
    let mut lines = vec!["Verification certificate".to_string()];
    lines.extend(text.lines().map(|line| line.to_string()));
    lines.push("signature".to_string());
    for chunk in signature_hex.as_bytes().chunks(64) {
        lines.push(String::from_utf8_lossy(chunk).into_owned());
    }
    let mut body = String::from("BT\n/F1 8 Tf\n36 760 Td\n");
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            body.push_str("0 -12 Td\n");
        }
        body.push_str(&pdf_literal(line));
        body.push_str(" Tj\n");
    }
    body.push_str("ET\n");
    body.into_bytes()
}

fn attest_dict(document: &Document) -> Result<&Dictionary, DeskError> {
    let root_id = document
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .map_err(|_| DeskError::Pdf("PDF catalog is missing.".to_string()))?;
    let catalog = document
        .get_object(root_id)
        .map_err(|_| DeskError::Pdf("PDF catalog is missing.".to_string()))?
        .as_dict()
        .map_err(|_| DeskError::Pdf("PDF catalog is missing.".to_string()))?;
    match catalog.get(b"APAttest") {
        Ok(Object::Dictionary(dict)) => Ok(dict),
        Ok(Object::Reference(id)) => document
            .get_object(*id)
            .map_err(|_| incomplete_pdf())?
            .as_dict()
            .map_err(|_| incomplete_pdf()),
        _ => Err(incomplete_pdf()),
    }
}

fn incomplete_pdf() -> DeskError {
    DeskError::Pdf("Certificate attestation is incomplete.".to_string())
}

fn incomplete() -> VerificationResult {
    VerificationResult {
        shape_ok: false,
        signature_checked: false,
        detail: "Certificate attestation is incomplete.".to_string(),
    }
}

fn dict_text(dict: &Dictionary, key: &[u8]) -> Option<String> {
    match dict.get(key).ok()? {
        Object::String(bytes, _) => Some(String::from_utf8_lossy(bytes).into_owned()),
        _ => None,
    }
}

fn parse_attestation(bytes: &[u8]) -> Option<AttestationPayload> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut algorithm = None;
    let mut seat = None;
    let mut input_sha256 = None;
    let mut output_sha256 = None;
    let mut redaction_count = None;
    let mut reason = None;
    let mut boxes = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let (key, value) = line.split_once('=')?;
        match key {
            "algorithm" if algorithm.is_none() => algorithm = Some(value.to_string()),
            "seat" if seat.is_none() => seat = Some(value.to_string()),
            "input_sha256" if input_sha256.is_none() => input_sha256 = Some(value.to_string()),
            "output_sha256" if output_sha256.is_none() => output_sha256 = Some(value.to_string()),
            "redaction_count" if redaction_count.is_none() => {
                redaction_count = Some(value.parse::<u32>().ok()?)
            }
            "reason" if reason.is_none() => reason = Some(value.to_string()),
            "box" => boxes.push(value.to_string()),
            _ => return None,
        }
    }
    let redaction_count = redaction_count?;
    if redaction_count != u32::try_from(boxes.len()).ok()? {
        return None;
    }
    let box_pages = boxes
        .iter()
        .map(|item| item.split(':').next()?.parse::<u32>().ok())
        .collect::<Option<Vec<_>>>()?;
    Some(AttestationPayload {
        algorithm: algorithm?,
        seat: seat?,
        input_sha256: input_sha256?,
        output_sha256: output_sha256?,
        redaction_count,
        box_pages,
        reason: reason?,
        boxes,
    })
}

fn normalize_spec(spec: RedactionSpec) -> Result<RedactionSpec, DeskError> {
    let reason = spec.reason.trim();
    let reason_len = reason.chars().count();
    if !(1..=200).contains(&reason_len) || reason.chars().any(|ch| ch.is_control()) {
        return Err(DeskError::Invalid(
            "Redaction reason must be 1 to 200 characters.".to_string(),
        ));
    }
    if spec.boxes.is_empty() {
        return Err(DeskError::Invalid(
            "Redaction spec needs at least one box.".to_string(),
        ));
    }
    if spec.boxes.iter().any(|item| !box_ok(item)) {
        return Err(DeskError::Invalid(
            "Each redaction box needs a page of 1 or more and a positive width and height."
                .to_string(),
        ));
    }
    Ok(RedactionSpec {
        boxes: spec.boxes,
        reason: reason.to_string(),
    })
}

fn sorted_boxes(boxes: &[RedactionBox]) -> Vec<RedactionBox> {
    let mut boxes = boxes.to_vec();
    boxes.sort_by(|left, right| {
        left.page
            .cmp(&right.page)
            .then(quant(left.y).cmp(&quant(right.y)))
            .then(quant(left.x).cmp(&quant(right.x)))
            .then(quant(left.width).cmp(&quant(right.width)))
            .then(quant(left.height).cmp(&quant(right.height)))
    });
    boxes
}

fn quant(value: f32) -> i64 {
    (value * 10000.0).round() as i64
}

fn box_ok(item: &RedactionBox) -> bool {
    item.page >= 1
        && item.x.is_finite()
        && item.y.is_finite()
        && item.width.is_finite()
        && item.height.is_finite()
        && item.width > 0.0
        && item.height > 0.0
}

fn sha_ok(value: &str) -> bool {
    super::require_sha256(value).is_ok()
}

fn push_line(body: &mut String, key: &str, value: &str) {
    body.push_str(key);
    body.push('=');
    body.push_str(value);
    body.push('\n');
}

fn graphics_balanced(operations: &[Operation]) -> bool {
    let mut depth = 0i32;
    for operation in operations {
        match operation.operator.as_str() {
            "q" => depth += 1,
            "Q" => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

fn require_numbers(operation: &Operation, count: usize) -> Result<Vec<f32>, DeskError> {
    if operation.operands.len() < count {
        return Err(text_operator_error());
    }
    let mut numbers = Vec::with_capacity(count);
    for operand in operation.operands.iter().take(count) {
        numbers.push(number(operand).ok_or_else(text_operator_error)?);
    }
    Ok(numbers)
}

fn text_operator_error() -> DeskError {
    DeskError::Pdf("Page content has a text operator that cannot be read.".to_string())
}

fn number(object: &Object) -> Option<f32> {
    match object {
        Object::Integer(value) => Some(*value as f32),
        Object::Real(value) => Some(*value),
        _ => None,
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

impl GraphicsState {
    fn identity() -> Self {
        Self {
            ctm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            text: TextState {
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
            },
        }
    }
}

fn apply_td(text: &mut TextState, tx: f32, ty: f32) {
    text.line_x += tx * text.scale_x;
    text.line_y += ty * text.scale_y;
    text.x = text.line_x;
    text.y = text.line_y;
}

fn apply_t_star(text: &mut TextState) {
    apply_td(text, 0.0, -text.leading);
}

fn apply_tm(text: &mut TextState, a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) {
    text.rotated = b.abs() > 0.001 || c.abs() > 0.001;
    text.scale_x = a;
    text.scale_y = d;
    text.x = e;
    text.y = f;
    text.line_x = e;
    text.line_y = f;
}

fn run_raw(text: &TextState, bytes: &[u8], adjustments: f32) -> f32 {
    let mut raw = adjustments;
    for byte in bytes {
        raw += 0.5 * text.font_size + text.char_spacing;
        if *byte == b' ' {
            raw += text.word_spacing;
        }
    }
    raw * text.scale_percent / 100.0
}

fn run_hits(state: &GraphicsState, raw: f32, boxes: &[RedactionBox]) -> bool {
    if boxes.is_empty() {
        return false;
    }
    if state.text.rotated
        || !axis_aligned(&state.ctm)
        || state.ctm[0] < 0.0
        || state.ctm[3] < 0.0
        || state.text.scale_x < 0.0
        || state.text.scale_y < 0.0
    {
        return true;
    }
    let (origin_x, origin_y) = map_point(state.ctm, state.text.x, state.text.y);
    let width = (state.ctm[0] * state.text.scale_x * raw).abs().max(0.01);
    let height = (state.ctm[3] * state.text.scale_y * state.text.font_size)
        .abs()
        .max(0.01);
    let descent = height * 0.2;
    let run = RedactionBox {
        page: 0,
        x: origin_x,
        y: origin_y - descent,
        width,
        height: height + descent,
    };
    boxes.iter().any(|item| rects_intersect(&run, item))
}

fn image_hits(ctm: &[f32; 6], boxes: &[RedactionBox]) -> bool {
    let corners = [(0.0f32, 0.0f32), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
    let mapped = corners.map(|(x, y)| map_point(*ctm, x, y));
    let min_x = mapped.iter().map(|point| point.0).fold(f32::MAX, f32::min);
    let max_x = mapped.iter().map(|point| point.0).fold(f32::MIN, f32::max);
    let min_y = mapped.iter().map(|point| point.1).fold(f32::MAX, f32::min);
    let max_y = mapped.iter().map(|point| point.1).fold(f32::MIN, f32::max);
    let image = RedactionBox {
        page: 0,
        x: min_x,
        y: min_y,
        width: (max_x - min_x).max(0.01),
        height: (max_y - min_y).max(0.01),
    };
    boxes.iter().any(|item| rects_intersect(&image, item))
}

fn rects_intersect(left: &RedactionBox, right: &RedactionBox) -> bool {
    left.x < right.x + right.width
        && left.x + left.width > right.x
        && left.y < right.y + right.height
        && left.y + left.height > right.y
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

fn reference_count(document: &Document, id: ObjectId) -> usize {
    let mut count = 0usize;
    count_refs(
        &Object::Dictionary(document.trailer.clone()),
        id,
        &mut count,
    );
    for object in document.objects.values() {
        count_refs(object, id, &mut count);
    }
    count
}

fn count_refs(object: &Object, id: ObjectId, count: &mut usize) {
    match object {
        Object::Reference(found) if *found == id => *count += 1,
        Object::Array(items) => {
            for item in items {
                count_refs(item, id, count);
            }
        }
        Object::Dictionary(dict) => {
            for (_, value) in dict.iter() {
                count_refs(value, id, count);
            }
        }
        Object::Stream(stream) => {
            for (_, value) in stream.dict.iter() {
                count_refs(value, id, count);
            }
        }
        _ => {}
    }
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

fn desk_signing_key() -> SigningKey {
    SigningKey::from_bytes(&DESK_ATTESTATION_SEED)
}

fn verify_bytes(message: &[u8], signature: &[u8; 64]) -> bool {
    let Ok(signature) = Signature::from_slice(signature) else {
        return false;
    };
    desk_signing_key()
        .verifying_key()
        .verify(message, &signature)
        .is_ok()
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(text.len() / 2);
    let mut index = 0;
    while index < bytes.len() {
        let high = hex_value(bytes[index])?;
        let low = hex_value(bytes[index + 1])?;
        out.push((high << 4) | low);
        index += 2;
    }
    Some(out)
}

fn decode_hex_64(text: &str) -> Option<[u8; 64]> {
    let bytes = decode_hex(text)?;
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 64];
    out.copy_from_slice(&bytes);
    Some(out)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::licensing::{license_public_key, EVAL_KEY_UNEXPIRED};

    #[test]
    fn attestation_shape_is_stable() {
        let spec = RedactionSpec {
            boxes: vec![RedactionBox {
                page: 2,
                x: 10.0,
                y: 20.0,
                width: 30.0,
                height: 40.0,
            }],
            reason: "Account number".to_string(),
        };
        let job = authorize_redaction(spec, EVAL_KEY_UNEXPIRED).expect("job");
        let sha_in = "ab".repeat(32);
        let sha_out = "cd".repeat(32);
        let payload = attestation_payload(&job, &sha_in, &sha_out).expect("payload");
        assert_eq!(payload.algorithm, "Ed25519");
        assert_eq!(payload.seat, "ALPHA-01");
        assert_eq!(payload.redaction_count, 1);
        assert_eq!(payload.box_pages, vec![2]);
        assert_eq!(payload.reason, "Account number");
        assert_eq!(payload.boxes, vec!["2:10.0000:20.0000:30.0000:40.0000"]);
        let review = review_attestation(&payload);
        assert!(review.shape_ok);
        assert!(!review.signature_checked);
        let encoded = serde_json::to_string(&payload).unwrap();
        let again: AttestationPayload = serde_json::from_str(&encoded).unwrap();
        assert_eq!(again, payload);

        let mut broken = payload.clone();
        broken.algorithm = "none".to_string();
        assert!(!review_attestation(&broken).shape_ok);

        let signed = sign_attestation(&payload).expect("sign");
        let verified = verify_attestation(&signed.payload, &signed.signature_hex);
        assert!(verified.shape_ok);
        assert!(verified.signature_checked);
        assert_eq!(verified.detail, "Signature matches.");
        let mut flipped = signed.signature_hex.clone();
        let replacement = if flipped.starts_with('a') { "b" } else { "a" };
        flipped.replace_range(0..1, replacement);
        let rejected = verify_attestation(&signed.payload, &flipped);
        assert!(rejected.signature_checked);
        assert_eq!(rejected.detail, "Signature does not match.");
        assert_ne!(attestation_public_key(), *license_public_key());
        let again = sign_attestation(&payload).expect("sign again");
        assert_eq!(again.signature_hex, signed.signature_hex);
    }

    #[test]
    fn text_inside_a_box_is_reported_from_the_content_stream() {
        let covered = RedactionBox {
            page: 1,
            x: 60.0,
            y: 710.0,
            width: 120.0,
            height: 30.0,
        };
        let missed = RedactionBox {
            page: 1,
            x: 10.0,
            y: 10.0,
            width: 20.0,
            height: 20.0,
        };
        let content = b"BT /F1 12 Tf 72 720 Td (Hello) Tj ET";
        let hits = text_inside_boxes(content, &[covered.clone()]).expect("hits");
        assert_eq!(hits, vec!["Hello".to_string()]);
        let clear = text_inside_boxes(content, &[missed]).expect("miss");
        assert!(clear.is_empty());
        let painted = b"q\n0 0 0 rg\n60.0000 710.0000 120.0000 30.0000 re\nf\nQ\nBT /F1 12 Tf 72 720 Td (Hello) Tj ET";
        let still = text_inside_boxes(painted, &[covered]).expect("paint does not hide text");
        assert_eq!(still, vec!["Hello".to_string()]);
    }
}
