//! True PDF redaction and the Ed25519 verification certificate.
//!
//! Redaction removes text runs and image draws that intersect a box, deletes the image objects,
//! and paints black rectangles. The black mark is drawn after the operators are removed.
//! The page is read again and rejected when target text still intersects a box.
//! Text width uses one em per byte so a short estimate cannot leave a glyph in the box.
//! Rotated text and rotated transforms are measured from the corners of that run.
//! A run is removed only when those corners meet a redaction box on the same page.
//! Image masks that belong only to a removed image are removed with that image.
//! Annotations whose rectangles meet a box are removed with their appearance streams.
//! Marked content actual text on a page with a box is removed because that string has no position.
//! A form XObject is opened, including a form nested inside another form.
//! Text and images inside the form are measured in page space.
//! A form that sits outside every box keeps its visible text.
//! A form whose content cannot be read is rejected so hidden text is not skipped.
//! Inline images on a page content stream are refused.
//! The entitlement check runs before output bytes are produced.
//! The saved bytes are loaded again and checked before the certificate is signed.
//! The certificate signs the input hash, output hash, seat, reason,
//! and boxes with the desk attestation key. That key is not the license key.
//! A certificate detects a change to the signed payload or the redacted file hash.
//! The signing seed is compiled into this program so the check stays offline and repeatable.
//! Redaction does not open a socket.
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
    tm: [f32; 6],
    tlm: [f32; 6],
    font_size: f32,
    leading: f32,
    char_spacing: f32,
    word_spacing: f32,
    scale_percent: f32,
}

#[derive(Clone)]
struct GraphicsState {
    ctm: [f32; 6],
    text: TextState,
}

struct PagePlan {
    content: Vec<u8>,
    images_to_delete: Vec<ObjectId>,
    boxes: Vec<RedactionBox>,
    form_ids: Vec<ObjectId>,
}

struct FormNote {
    matrix: [f32; 6],
    resources: Dictionary,
    operations: Vec<Operation>,
    placements: Vec<[f32; 6]>,
    bbox: Option<[f32; 4]>,
}

struct LoadedForm {
    matrix: [f32; 6],
    bbox: Option<[f32; 4]>,
    resources: Dictionary,
    operations: Vec<Operation>,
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
        scrub_property_resources(&mut document, *page_id)?;
        let plan = plan_page(&mut document, *page_id, &page_boxes)?;
        let hits = text_inside_boxes(&plan.content, &page_boxes)?;
        if !hits.is_empty() {
            return Err(DeskError::Pdf(
                "Residual text remains in a redaction region.".to_string(),
            ));
        }
        plans.push((*page_id, plan));
    }
    let mut images = Vec::new();
    let mut masks = Vec::new();
    for (page_id, plan) in plans {
        install_content(&mut document, page_id, plan.content.clone())?;
        if !plan.images_to_delete.is_empty() {
            if page_resources_shared(&document, page_id) {
                return Err(DeskError::Pdf(
                    "Shared image XObjects are not redacted.".to_string(),
                ));
            }
            for id in &plan.images_to_delete {
                if pdf_engine::reference_count(&document, *id) != 1 {
                    return Err(DeskError::Pdf(
                        "Shared image XObjects are not redacted.".to_string(),
                    ));
                }
                masks.extend(exclusive_masks(&document, *id)?);
            }
            unlink_images(&mut document, page_id, &plan.images_to_delete)?;
            for form_id in &plan.form_ids {
                unlink_form_images(&mut document, *form_id, &plan.images_to_delete)?;
            }
        }
        redact_annotations(&mut document, page_id, &plan.boxes)?;
        images.extend(plan.images_to_delete);
    }
    images.sort_unstable();
    images.dedup();
    masks.sort_unstable();
    masks.dedup();
    for id in images.into_iter().chain(masks) {
        document.delete_object(id);
    }
    pdf_engine::recompute_max_id(&mut document);
    let bytes = pdf_engine::save_pdf_bytes(&mut document)
        .map_err(|err| DeskError::Pdf(format!("Could not write the PDF: {err}")))?;
    let echoed = bytes.clone();
    let output_sha256 = super::checked_sha256_read_back(&bytes, &echoed)?;
    let reread = pdf_engine::load_pdf_bytes(&echoed).map_err(DeskError::Pdf)?;
    confirm_redaction(&reread, &boxes)?;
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
            "BT" => reset_text_line(&mut state.text),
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
    document: &mut Document,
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
    let mut notes = BTreeMap::new();
    let mut form_stack = Vec::new();
    let (kept, mut images) = filter_operations(
        document,
        page_id,
        &operations,
        boxes,
        &mut notes,
        &mut form_stack,
    )?;
    if !form_stack.is_empty() {
        return Err(form_unreadable());
    }
    commit_forms(document, &notes, boxes, &mut images)?;
    let form_ids = notes.keys().copied().collect();
    let encoded = if kept.is_empty() {
        Vec::new()
    } else {
        Content { operations: kept }
            .encode()
            .map_err(|err| DeskError::Pdf(format!("Could not write page content: {err}")))?
    };
    Ok(PagePlan {
        content: wrap_black_boxes(&encoded, boxes),
        images_to_delete: image_ids_to_delete(&images)?,
        boxes: boxes.to_vec(),
        form_ids,
    })
}

fn filter_operations(
    document: &Document,
    page_id: ObjectId,
    operations: &[Operation],
    boxes: &[RedactionBox],
    notes: &mut BTreeMap<ObjectId, FormNote>,
    form_stack: &mut Vec<ObjectId>,
) -> Result<(Vec<Operation>, BTreeMap<ObjectId, (bool, bool)>), DeskError> {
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
                reset_text_line(&mut state.text);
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
            "BDC" | "DP" => {
                let mut operation = operation.clone();
                scrub_inline_property(&mut operation);
                kept.push(operation);
            }
            "Do" => {
                let name = operation.operands.first().and_then(name_text).ok_or_else(|| {
                    DeskError::Pdf("Page content has an XObject that cannot be read.".to_string())
                })?;
                if let XObjectKind::Form(id) = pdf_engine::xobject_kind(document, page_id, &name) {
                    note_form_use(document, id, state.ctm, notes, form_stack)?;
                    kept.push(operation.clone());
                } else if show_xobject(document, page_id, operation, &state, boxes, &mut images)? {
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
    Ok((kept, images))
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
    advance_text(&mut state.text, raw);
    Ok((hit, pdf_engine::decode_pdf_text(&bytes)))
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
            if hit && page_inherits_resources(document, page_id) {
                return Err(DeskError::Pdf(
                    "Shared image XObjects are not redacted.".to_string(),
                ));
            }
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

fn image_ids_to_delete(
    images: &BTreeMap<ObjectId, (bool, bool)>,
) -> Result<Vec<ObjectId>, DeskError> {
    let mut delete_ids = Vec::new();
    for (id, (kept_draw, removed_draw)) in images {
        if *removed_draw && *kept_draw {
            return Err(DeskError::Pdf(
                "An image is drawn both inside and outside a redaction box.".to_string(),
            ));
        }
        if *removed_draw {
            delete_ids.push(*id);
        }
    }
    Ok(delete_ids)
}

fn form_unreadable() -> DeskError {
    DeskError::Pdf("Form XObject content cannot be read.".to_string())
}

fn residual_text() -> DeskError {
    DeskError::Pdf("Residual text remains in a redaction region.".to_string())
}

fn form_both_sides() -> DeskError {
    DeskError::Pdf(
        "A form XObject is drawn both inside and outside a redaction box.".to_string(),
    )
}

enum DrawKeep {
    Keep,
    Drop,
}

fn placement_span(hits: usize, total: usize) -> Result<DrawKeep, DeskError> {
    if total > 0 && hits > 0 && hits < total {
        return Err(form_both_sides());
    }
    if hits > 0 {
        Ok(DrawKeep::Drop)
    } else {
        Ok(DrawKeep::Keep)
    }
}

fn confirm_redaction(document: &Document, boxes: &[RedactionBox]) -> Result<(), DeskError> {
    for (page_number, page_id) in document.get_pages() {
        let page_boxes = boxes
            .iter()
            .filter(|item| item.page == page_number)
            .cloned()
            .collect::<Vec<_>>();
        if page_boxes.is_empty() {
            continue;
        }
        let bytes = pdf_engine::plain_page_content(document, page_id).map_err(DeskError::Pdf)?;
        if !text_inside_boxes(&bytes, &page_boxes)?.is_empty() {
            return Err(residual_text());
        }
        let mut notes = BTreeMap::new();
        let mut stack = Vec::new();
        note_content_forms(document, page_id, &bytes, &mut notes, &mut stack)?;
        for (id, note) in &notes {
            if form_properties_need_scrub(document, *id)? {
                return Err(residual_text());
            }
            let mut images = BTreeMap::new();
            if rewrite_form(document, note, &page_boxes, &mut images)?.is_some() {
                return Err(residual_text());
            }
        }
    }
    Ok(())
}

fn note_content_forms(
    document: &Document,
    page_id: ObjectId,
    bytes: &[u8],
    notes: &mut BTreeMap<ObjectId, FormNote>,
    stack: &mut Vec<ObjectId>,
) -> Result<(), DeskError> {
    if bytes.is_empty() {
        return Ok(());
    }
    let operations = Content::decode(bytes)
        .map_err(|_| form_unreadable())?
        .operations;
    if !graphics_balanced(&operations) {
        return Err(form_unreadable());
    }
    let mut state = GraphicsState::identity();
    let mut graphics = Vec::new();
    for operation in &operations {
        match operation.operator.as_str() {
            "q" => graphics.push(state.clone()),
            "Q" => {
                state = graphics.pop().ok_or_else(form_unreadable)?;
            }
            "cm" => {
                let nums = require_numbers(operation, 6).map_err(|_| form_unreadable())?;
                state.ctm = concat_cm(
                    [nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]],
                    state.ctm,
                );
            }
            "Do" => {
                let name = operation
                    .operands
                    .first()
                    .and_then(name_text)
                    .ok_or_else(form_unreadable)?;
                if let XObjectKind::Form(id) = pdf_engine::xobject_kind(document, page_id, &name) {
                    note_form_use(document, id, state.ctm, notes, stack)?;
                }
            }
            _ => {}
        }
    }
    if !graphics.is_empty() {
        return Err(form_unreadable());
    }
    Ok(())
}

fn note_form_use(
    document: &Document,
    form_id: ObjectId,
    do_ctm: [f32; 6],
    notes: &mut BTreeMap<ObjectId, FormNote>,
    stack: &mut Vec<ObjectId>,
) -> Result<(), DeskError> {
    if stack.contains(&form_id) || stack.len() >= 8 {
        return Err(form_unreadable());
    }
    let (matrix, operations, resources) = if notes.contains_key(&form_id) {
        let note = notes.get(&form_id).ok_or_else(form_unreadable)?;
        (note.matrix, note.operations.clone(), note.resources.clone())
    } else {
        let loaded = load_form(document, form_id)?;
        let matrix = loaded.matrix;
        let operations = loaded.operations.clone();
        let resources = loaded.resources.clone();
        notes.insert(
            form_id,
            FormNote {
                matrix,
                resources: loaded.resources,
                operations: loaded.operations,
                placements: Vec::new(),
                bbox: loaded.bbox,
            },
        );
        (matrix, operations, resources)
    };
    let placement = concat_cm(matrix, do_ctm);
    notes
        .get_mut(&form_id)
        .ok_or_else(form_unreadable)?
        .placements
        .push(placement);
    stack.push(form_id);
    let result = record_nested_forms(document, &operations, &resources, placement, notes, stack);
    stack.pop();
    result
}

fn record_nested_forms(
    document: &Document,
    operations: &[Operation],
    resources: &Dictionary,
    initial_ctm: [f32; 6],
    notes: &mut BTreeMap<ObjectId, FormNote>,
    stack: &mut Vec<ObjectId>,
) -> Result<(), DeskError> {
    let mut ctm = initial_ctm;
    let mut graphics = Vec::new();
    for operation in operations {
        match operation.operator.as_str() {
            "q" => graphics.push(ctm),
            "Q" => {
                ctm = graphics.pop().ok_or_else(form_unreadable)?;
            }
            "cm" => {
                let nums = require_numbers(operation, 6).map_err(|_| form_unreadable())?;
                ctm = concat_cm([nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]], ctm);
            }
            "Do" => {
                let name = operation
                    .operands
                    .first()
                    .and_then(name_text)
                    .ok_or_else(form_unreadable)?;
                if let XObjectKind::Form(id) = xobject_in_resources(document, resources, &name) {
                    note_form_use(document, id, ctm, notes, stack)?;
                }
            }
            _ => {}
        }
    }
    if !graphics.is_empty() {
        return Err(form_unreadable());
    }
    Ok(())
}

fn load_form(document: &Document, form_id: ObjectId) -> Result<LoadedForm, DeskError> {
    let (dict, bytes) = {
        let object = document.get_object(form_id).map_err(|_| form_unreadable())?;
        let stream = object.as_stream().map_err(|_| form_unreadable())?;
        let dict = stream.dict.clone();
        let bytes = stream.get_plain_content().map_err(|_| form_unreadable())?;
        (dict, bytes)
    };
    let matrix = form_matrix(&dict)?;
    let bbox = form_bbox(document, &dict)?;
    let resources = form_resource_dict(document, &dict)?;
    let operations = if bytes.is_empty() {
        Vec::new()
    } else {
        Content::decode(&bytes)
            .map_err(|_| form_unreadable())?
            .operations
    };
    if !graphics_balanced(&operations) {
        return Err(form_unreadable());
    }
    Ok(LoadedForm {
        matrix,
        bbox,
        resources,
        operations,
    })
}

fn form_matrix(dict: &Dictionary) -> Result<[f32; 6], DeskError> {
    match dict.get(b"Matrix") {
        Err(_) => Ok([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
        Ok(object) => {
            let numbers = array_numbers(object)?;
            if numbers.len() != 6 {
                return Err(form_unreadable());
            }
            Ok([
                numbers[0],
                numbers[1],
                numbers[2],
                numbers[3],
                numbers[4],
                numbers[5],
            ])
        }
    }
}

fn form_bbox(document: &Document, dict: &Dictionary) -> Result<Option<[f32; 4]>, DeskError> {
    let Ok(object) = dict.get(b"BBox") else {
        return Ok(None);
    };
    let object = match object {
        Object::Reference(id) => document
            .get_object(*id)
            .map_err(|_| form_unreadable())?
            .clone(),
        other => other.clone(),
    };
    let numbers = array_numbers(&object)?;
    if numbers.len() != 4 {
        return Err(form_unreadable());
    }
    Ok(Some([numbers[0], numbers[1], numbers[2], numbers[3]]))
}

fn array_numbers(object: &Object) -> Result<Vec<f32>, DeskError> {
    let items = match object {
        Object::Array(items) => items,
        _ => return Err(form_unreadable()),
    };
    let mut numbers = Vec::with_capacity(items.len());
    for item in items {
        let value = number(item).ok_or_else(form_unreadable)?;
        if !value.is_finite() {
            return Err(form_unreadable());
        }
        numbers.push(value);
    }
    Ok(numbers)
}

fn form_resource_dict(document: &Document, dict: &Dictionary) -> Result<Dictionary, DeskError> {
    match dict.get(b"Resources") {
        Err(_) => Ok(Dictionary::new()),
        Ok(Object::Dictionary(resources)) => Ok(resources.clone()),
        Ok(Object::Reference(id)) => document
            .get_object(*id)
            .ok()
            .and_then(|object| object.as_dict().ok())
            .cloned()
            .ok_or_else(form_unreadable),
        _ => Err(form_unreadable()),
    }
}

fn xobject_in_resources(document: &Document, resources: &Dictionary, name: &str) -> XObjectKind {
    let Ok(xobjects) = resources.get(b"XObject") else {
        return XObjectKind::Missing;
    };
    let xobjects = match xobjects {
        Object::Dictionary(dict) => dict.clone(),
        Object::Reference(id) => match document.get_object(*id).and_then(Object::as_dict) {
            Ok(dict) => dict.clone(),
            Err(_) => return XObjectKind::Missing,
        },
        _ => return XObjectKind::Missing,
    };
    let Ok(value) = xobjects.get(name.as_bytes()) else {
        return XObjectKind::Missing;
    };
    let id = match value {
        Object::Reference(id) => *id,
        _ => return XObjectKind::NotIndirect,
    };
    let Some(object) = document.get_object(id).ok() else {
        return XObjectKind::Missing;
    };
    let subtype = match object {
        Object::Stream(stream) => stream.dict.get(b"Subtype").and_then(Object::as_name).ok(),
        Object::Dictionary(dict) => dict.get(b"Subtype").and_then(Object::as_name).ok(),
        _ => None,
    };
    match subtype {
        Some(b"Image") => XObjectKind::Image(id),
        Some(b"Form") => XObjectKind::Form(id),
        _ => XObjectKind::Other(id),
    }
}

fn commit_forms(
    document: &mut Document,
    notes: &BTreeMap<ObjectId, FormNote>,
    boxes: &[RedactionBox],
    images: &mut BTreeMap<ObjectId, (bool, bool)>,
) -> Result<(), DeskError> {
    let ids: Vec<ObjectId> = notes.keys().copied().collect();
    for id in ids {
        let note = notes.get(&id).ok_or_else(form_unreadable)?;
        let rewritten = rewrite_form(document, note, boxes, images)?;
        let scrub = form_properties_need_scrub(document, id)?;
        if rewritten.is_none() && !scrub {
            continue;
        }
        if pdf_engine::reference_count(document, id) != 1 {
            return Err(DeskError::Pdf(
                "Shared form XObjects are not redacted.".to_string(),
            ));
        }
        if scrub {
            scrub_form_properties(document, id)?;
        }
        if let Some(operations) = rewritten {
            let encoded = if operations.is_empty() {
                Vec::new()
            } else {
                Content { operations }
                    .encode()
                    .map_err(|_| form_unreadable())?
            };
            match document.get_object_mut(id) {
                Ok(Object::Stream(stream)) => stream.set_plain_content(encoded),
                _ => return Err(form_unreadable()),
            }
        }
    }
    Ok(())
}

fn rewrite_form(
    document: &Document,
    note: &FormNote,
    boxes: &[RedactionBox],
    images: &mut BTreeMap<ObjectId, (bool, bool)>,
) -> Result<Option<Vec<Operation>>, DeskError> {
    if note.placements.is_empty() {
        return Err(form_unreadable());
    }
    let mut text = GraphicsState::identity().text;
    let mut ctms = note.placements.clone();
    let mut saved: Vec<(TextState, Vec<[f32; 6]>)> = Vec::new();
    let mut kept = Vec::new();
    let mut changed = false;
    let outside = placements_outside(note.bbox, &note.placements, boxes);
    for operation in &note.operations {
        match operation.operator.as_str() {
            "q" => {
                saved.push((text.clone(), ctms.clone()));
                kept.push(operation.clone());
            }
            "Q" => {
                let (previous, previous_ctms) = saved.pop().ok_or_else(form_unreadable)?;
                text = previous;
                ctms = previous_ctms;
                kept.push(operation.clone());
            }
            "cm" => {
                let nums = require_numbers(operation, 6).map_err(|_| form_unreadable())?;
                let cm = [nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]];
                for ctm in &mut ctms {
                    *ctm = concat_cm(cm, *ctm);
                }
                kept.push(operation.clone());
            }
            "BT" => {
                reset_text_line(&mut text);
                kept.push(operation.clone());
            }
            "ET" => kept.push(operation.clone()),
            "Tm" => {
                let nums = require_numbers(operation, 6).map_err(|_| form_unreadable())?;
                apply_tm(
                    &mut text,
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
                let nums = require_numbers(operation, 2).map_err(|_| form_unreadable())?;
                apply_td(&mut text, nums[0], nums[1]);
                kept.push(operation.clone());
            }
            "TD" => {
                let nums = require_numbers(operation, 2).map_err(|_| form_unreadable())?;
                text.leading = -nums[1];
                apply_td(&mut text, nums[0], nums[1]);
                kept.push(operation.clone());
            }
            "T*" => {
                apply_t_star(&mut text);
                kept.push(operation.clone());
            }
            "Tf" => {
                let size = operation
                    .operands
                    .get(1)
                    .and_then(number)
                    .ok_or_else(form_unreadable)?;
                text.font_size = size;
                kept.push(operation.clone());
            }
            "Tc" => {
                let nums = require_numbers(operation, 1).map_err(|_| form_unreadable())?;
                text.char_spacing = nums[0];
                kept.push(operation.clone());
            }
            "Tw" => {
                let nums = require_numbers(operation, 1).map_err(|_| form_unreadable())?;
                text.word_spacing = nums[0];
                kept.push(operation.clone());
            }
            "Tz" => {
                let nums = require_numbers(operation, 1).map_err(|_| form_unreadable())?;
                text.scale_percent = nums[0];
                kept.push(operation.clone());
            }
            "TL" => {
                let nums = require_numbers(operation, 1).map_err(|_| form_unreadable())?;
                text.leading = nums[0];
                kept.push(operation.clone());
            }
            "Tj" | "TJ" | "'" | "\"" => match consume_text(operation, &mut text, &ctms, boxes)? {
                DrawKeep::Keep => kept.push(operation.clone()),
                DrawKeep::Drop => changed = true,
            },
            "BDC" | "DP" => {
                let mut operation = operation.clone();
                if operation_has_hidden(&operation) {
                    changed = true;
                    scrub_inline_property(&mut operation);
                }
                kept.push(operation);
            }
            "Do" => {
                let name = operation
                    .operands
                    .first()
                    .and_then(name_text)
                    .ok_or_else(form_unreadable)?;
                match xobject_in_resources(document, &note.resources, &name) {
                    XObjectKind::Form(_) => kept.push(operation.clone()),
                    XObjectKind::Image(id) => match image_span(&ctms, boxes)? {
                        DrawKeep::Keep => {
                            let entry = images.entry(id).or_insert((false, false));
                            entry.0 = true;
                            kept.push(operation.clone());
                        }
                        DrawKeep::Drop => {
                            changed = true;
                            let entry = images.entry(id).or_insert((false, false));
                            entry.1 = true;
                        }
                    },
                    _ if outside => kept.push(operation.clone()),
                    _ => return Err(form_unreadable()),
                }
            }
            "BI" => {
                if outside {
                    kept.push(operation.clone());
                } else {
                    return Err(DeskError::Pdf(
                        "Inline images are not redacted.".to_string(),
                    ));
                }
            }
            _ => kept.push(operation.clone()),
        }
    }
    if !saved.is_empty() {
        return Err(form_unreadable());
    }
    if changed {
        Ok(Some(kept))
    } else {
        Ok(None)
    }
}

fn consume_text(
    operation: &Operation,
    text: &mut TextState,
    ctms: &[[f32; 6]],
    boxes: &[RedactionBox],
) -> Result<DrawKeep, DeskError> {
    let (bytes, adjustments) = shown_bytes(operation, text).map_err(|_| form_unreadable())?;
    let raw = run_raw(text, &bytes, adjustments);
    let keep = text_span(text, ctms, raw, boxes)?;
    advance_text(text, raw);
    Ok(keep)
}

fn text_span(
    text: &TextState,
    ctms: &[[f32; 6]],
    raw: f32,
    boxes: &[RedactionBox],
) -> Result<DrawKeep, DeskError> {
    let mut hits = 0;
    for ctm in ctms {
        let state = GraphicsState {
            ctm: *ctm,
            text: text.clone(),
        };
        if run_hits(&state, raw, boxes) {
            hits += 1;
        }
    }
    placement_span(hits, ctms.len())
}

fn image_span(ctms: &[[f32; 6]], boxes: &[RedactionBox]) -> Result<DrawKeep, DeskError> {
    let mut hits = 0;
    for ctm in ctms {
        if image_hits(ctm, boxes) {
            hits += 1;
        }
    }
    placement_span(hits, ctms.len())
}

fn placements_outside(
    bbox: Option<[f32; 4]>,
    placements: &[[f32; 6]],
    boxes: &[RedactionBox],
) -> bool {
    let Some(bbox) = bbox else {
        return false;
    };
    placements
        .iter()
        .all(|ctm| !bbox_hits(bbox, *ctm, boxes))
}

fn bbox_hits(bbox: [f32; 4], ctm: [f32; 6], boxes: &[RedactionBox]) -> bool {
    let (x0, x1) = ordered_pair(bbox[0], bbox[2]);
    let (y0, y1) = ordered_pair(bbox[1], bbox[3]);
    if x1 <= x0 || y1 <= y0 {
        return true;
    }
    let corners = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)];
    let mut min_x = f32::MAX;
    let mut min_y = f32::MAX;
    let mut max_x = f32::MIN;
    let mut max_y = f32::MIN;
    for (x, y) in corners {
        let (page_x, page_y) = map_point(ctm, x, y);
        if !page_x.is_finite() || !page_y.is_finite() {
            return true;
        }
        min_x = min_x.min(page_x);
        min_y = min_y.min(page_y);
        max_x = max_x.max(page_x);
        max_y = max_y.max(page_y);
    }
    let rect = RedactionBox {
        page: 0,
        x: min_x,
        y: min_y,
        width: (max_x - min_x).max(0.01),
        height: (max_y - min_y).max(0.01),
    };
    boxes.iter().any(|item| rects_intersect(&rect, item))
}

fn operation_has_hidden(operation: &Operation) -> bool {
    match operation.operands.last() {
        Some(Object::Dictionary(dict)) => has_hidden_text(dict),
        _ => false,
    }
}

fn form_properties_need_scrub(document: &Document, form_id: ObjectId) -> Result<bool, DeskError> {
    let resources_obj = {
        let object = document.get_object(form_id).map_err(|_| form_unreadable())?;
        let stream = object.as_stream().map_err(|_| form_unreadable())?;
        match stream.dict.get(b"Resources") {
            Err(_) => None,
            Ok(value) => Some(value.clone()),
        }
    };
    let Some(resources_obj) = resources_obj else {
        return Ok(false);
    };
    let resources = match resources_obj {
        Object::Dictionary(dict) => dict,
        Object::Reference(id) => document
            .get_object(id)
            .ok()
            .and_then(|object| object.as_dict().ok())
            .cloned()
            .ok_or_else(form_unreadable)?,
        _ => return Err(form_unreadable()),
    };
    Ok(properties_have_hidden(document, &resources))
}

fn scrub_form_properties(document: &mut Document, form_id: ObjectId) -> Result<(), DeskError> {
    let inline = {
        let object = document.get_object(form_id).map_err(|_| form_unreadable())?;
        let stream = object.as_stream().map_err(|_| form_unreadable())?;
        match stream.dict.get(b"Resources") {
            Err(_) => return Ok(()),
            Ok(Object::Dictionary(resources)) => match resources.get(b"Properties") {
                Err(_) => return Ok(()),
                Ok(Object::Dictionary(_)) => true,
                _ => false,
            },
            _ => false,
        }
    };
    if !inline {
        return Err(DeskError::Pdf(
            "Shared marked content properties are not redacted.".to_string(),
        ));
    }
    let object = document.get_object_mut(form_id).map_err(|_| form_unreadable())?;
    let stream = match object {
        Object::Stream(stream) => stream,
        _ => return Err(form_unreadable()),
    };
    let resources = match stream.dict.get_mut(b"Resources") {
        Ok(Object::Dictionary(resources)) => resources,
        _ => return Ok(()),
    };
    let properties = match resources.get_mut(b"Properties") {
        Ok(Object::Dictionary(properties)) => properties,
        _ => return Ok(()),
    };
    let keys: Vec<Vec<u8>> = properties.iter().map(|(key, _)| key.clone()).collect();
    for key in keys {
        match properties.get_mut(&key) {
            Ok(Object::Dictionary(dict)) => clear_hidden_text(dict),
            Ok(Object::Reference(_)) => {
                return Err(DeskError::Pdf(
                    "Shared marked content properties are not redacted.".to_string(),
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

fn unlink_form_images(
    document: &mut Document,
    form_id: ObjectId,
    image_ids: &[ObjectId],
) -> Result<(), DeskError> {
    if image_ids.is_empty() {
        return Ok(());
    }
    let resource_id = {
        let object = document.get_object(form_id).map_err(|_| form_unreadable())?;
        let stream = object.as_stream().map_err(|_| form_unreadable())?;
        match stream.dict.get(b"Resources") {
            Ok(Object::Reference(id)) => Some(*id),
            Ok(Object::Dictionary(_)) => None,
            _ => return Ok(()),
        }
    };
    if let Some(id) = resource_id {
        if pdf_engine::reference_count(document, id) > 1 {
            return Err(DeskError::Pdf(
                "Shared image XObjects are not redacted.".to_string(),
            ));
        }
        let object = document.get_object_mut(id).map_err(|_| form_unreadable())?;
        let dict = object.as_dict_mut().map_err(|_| form_unreadable())?;
        if let Ok(Object::Dictionary(xobjects)) = dict.get_mut(b"XObject") {
            remove_image_names(xobjects, image_ids);
        }
        return Ok(());
    }
    let object = document.get_object_mut(form_id).map_err(|_| form_unreadable())?;
    let stream = match object {
        Object::Stream(stream) => stream,
        _ => return Err(form_unreadable()),
    };
    if let Ok(Object::Dictionary(resources)) = stream.dict.get_mut(b"Resources") {
        if let Ok(Object::Dictionary(xobjects)) = resources.get_mut(b"XObject") {
            remove_image_names(xobjects, image_ids);
        }
    }
    Ok(())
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
        if pdf_engine::reference_count(document, *id) != 1 {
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
                tm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                tlm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                font_size: 12.0,
                leading: 0.0,
                char_spacing: 0.0,
                word_spacing: 0.0,
                scale_percent: 100.0,
            },
        }
    }
}

fn reset_text_line(text: &mut TextState) {
    text.tm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    text.tlm = text.tm;
}

fn apply_td(text: &mut TextState, tx: f32, ty: f32) {
    text.tlm = translate_text(text.tlm, tx, ty);
    text.tm = text.tlm;
}

fn translate_text(matrix: [f32; 6], tx: f32, ty: f32) -> [f32; 6] {
    let [a, b, c, d, e, f] = matrix;
    [a, b, c, d, a * tx + c * ty + e, b * tx + d * ty + f]
}

fn advance_text(text: &mut TextState, raw: f32) {
    let next_x = text.tm[0] * raw + text.tm[4];
    let next_y = text.tm[1] * raw + text.tm[5];
    text.tm[4] = next_x;
    text.tm[5] = next_y;
}

fn apply_t_star(text: &mut TextState) {
    apply_td(text, 0.0, -text.leading);
}

fn apply_tm(text: &mut TextState, a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) {
    let matrix = [a, b, c, d, e, f];
    text.tm = matrix;
    text.tlm = matrix;
}

fn run_raw(text: &TextState, bytes: &[u8], adjustments: f32) -> f32 {
    let mut raw = adjustments;
    for byte in bytes {
        raw += text.font_size + text.char_spacing;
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
    match run_rect(state, raw) {
        Some(run) => boxes.iter().any(|item| rects_intersect(&run, item)),
        None => true,
    }
}

fn run_rect(state: &GraphicsState, raw: f32) -> Option<RedactionBox> {
    if !raw.is_finite() || !state.text.font_size.is_finite() {
        return None;
    }
    let descent = state.text.font_size * 0.2;
    let corners = [
        (0.0, -descent),
        (raw, -descent),
        (0.0, state.text.font_size),
        (raw, state.text.font_size),
    ];
    let mut min_x = f32::MAX;
    let mut min_y = f32::MAX;
    let mut max_x = f32::MIN;
    let mut max_y = f32::MIN;
    for (x, y) in corners {
        let (user_x, user_y) = map_point(state.text.tm, x, y);
        let (page_x, page_y) = map_point(state.ctm, user_x, user_y);
        if !page_x.is_finite() || !page_y.is_finite() {
            return None;
        }
        min_x = min_x.min(page_x);
        min_y = min_y.min(page_y);
        max_x = max_x.max(page_x);
        max_y = max_y.max(page_y);
    }
    Some(RedactionBox {
        page: 0,
        x: min_x,
        y: min_y,
        width: (max_x - min_x).max(0.01),
        height: (max_y - min_y).max(0.01),
    })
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

fn concat_cm(cm: [f32; 6], ctm: [f32; 6]) -> [f32; 6] {
    let [a, b, c, d, e, f] = cm;
    let [a2, b2, c2, d2, e2, f2] = ctm;
    [
        a * a2 + b * c2,
        a * b2 + b * d2,
        c * a2 + d * c2,
        c * b2 + d * d2,
        e * a2 + f * c2 + e2,
        e * b2 + f * d2 + f2,
    ]
}

fn map_point(ctm: [f32; 6], x: f32, y: f32) -> (f32, f32) {
    let [a, b, c, d, e, f] = ctm;
    (a * x + c * y + e, b * x + d * y + f)
}

fn scrub_inline_property(operation: &mut Operation) {
    let Some(Object::Dictionary(dict)) = operation.operands.last_mut() else {
        return;
    };
    clear_hidden_text(dict);
}

fn clear_hidden_text(dict: &mut Dictionary) {
    dict.remove(b"ActualText");
    dict.remove(b"Alt");
    dict.remove(b"Contents");
}

fn has_hidden_text(dict: &Dictionary) -> bool {
    dict.get(b"ActualText").is_ok() || dict.get(b"Alt").is_ok() || dict.get(b"Contents").is_ok()
}

fn page_inherits_resources(document: &Document, page_id: ObjectId) -> bool {
    let Ok(page) = document.get_object(page_id) else {
        return false;
    };
    let Ok(dict) = page.as_dict() else {
        return false;
    };
    dict.get(b"Resources").is_err() && pdf_engine::page_resource_dict(document, page_id).is_some()
}

fn page_resources_shared(document: &Document, page_id: ObjectId) -> bool {
    let Ok(page) = document.get_object(page_id) else {
        return false;
    };
    let Ok(dict) = page.as_dict() else {
        return false;
    };
    let Ok(Object::Reference(id)) = dict.get(b"Resources") else {
        return false;
    };
    pdf_engine::reference_count(document, *id) > 1
}

fn exclusive_masks(document: &Document, image_id: ObjectId) -> Result<Vec<ObjectId>, DeskError> {
    let mut found = Vec::new();
    collect_masks(document, image_id, &mut found)?;
    Ok(found)
}

fn collect_masks(
    document: &Document,
    image_id: ObjectId,
    found: &mut Vec<ObjectId>,
) -> Result<(), DeskError> {
    let dict = match document.get_object(image_id) {
        Ok(Object::Stream(stream)) => stream.dict.clone(),
        Ok(Object::Dictionary(dict)) => dict.clone(),
        _ => return Ok(()),
    };
    for key in [b"SMask".as_slice(), b"Mask".as_slice()] {
        let Ok(Object::Reference(mask_id)) = dict.get(key) else {
            continue;
        };
        if found.contains(mask_id) {
            continue;
        }
        if pdf_engine::reference_count(document, *mask_id) != 1 {
            return Err(DeskError::Pdf(
                "Shared image masks are not redacted.".to_string(),
            ));
        }
        found.push(*mask_id);
        collect_masks(document, *mask_id, found)?;
    }
    Ok(())
}

fn unlink_images(
    document: &mut Document,
    page_id: ObjectId,
    image_ids: &[ObjectId],
) -> Result<(), DeskError> {
    let located = {
        let page = document
            .get_object(page_id)
            .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
        let dict = page
            .as_dict()
            .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
        let resource_id = match dict.get(b"Resources") {
            Ok(Object::Reference(id)) => Some(*id),
            Ok(Object::Dictionary(_)) => None,
            _ => return Ok(()),
        };
        let resources = if let Some(id) = resource_id {
            document
                .get_object(id)
                .map_err(|_| DeskError::Pdf("Resource object is missing.".to_string()))?
                .as_dict()
                .map_err(|_| DeskError::Pdf("Resource object is not a dictionary.".to_string()))?
        } else {
            dict.get(b"Resources")
                .map_err(|_| DeskError::Pdf("Page resources are not a dictionary.".to_string()))?
                .as_dict()
                .map_err(|_| DeskError::Pdf("Page resources are not a dictionary.".to_string()))?
        };
        let xobject_id = match resources.get(b"XObject") {
            Ok(Object::Reference(id)) => Some(*id),
            Ok(Object::Dictionary(_)) => None,
            _ => return Ok(()),
        };
        (resource_id, xobject_id)
    };
    let (resource_id, xobject_id) = located;
    if let Some(id) = xobject_id {
        let object = document
            .get_object_mut(id)
            .map_err(|_| DeskError::Pdf("XObject resource is missing.".to_string()))?;
        let dict = object
            .as_dict_mut()
            .map_err(|_| DeskError::Pdf("XObject resource is not a dictionary.".to_string()))?;
        remove_image_names(dict, image_ids);
        return Ok(());
    }
    let resources = if let Some(id) = resource_id {
        document
            .get_object_mut(id)
            .map_err(|_| DeskError::Pdf("Resource object is missing.".to_string()))?
            .as_dict_mut()
            .map_err(|_| DeskError::Pdf("Resource object is not a dictionary.".to_string()))?
    } else {
        let page = document
            .get_object_mut(page_id)
            .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
        let dict = page
            .as_dict_mut()
            .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
        match dict.get_mut(b"Resources") {
            Ok(Object::Dictionary(resources)) => resources,
            _ => return Ok(()),
        }
    };
    if let Ok(Object::Dictionary(xobjects)) = resources.get_mut(b"XObject") {
        remove_image_names(xobjects, image_ids);
    }
    Ok(())
}

fn remove_image_names(dict: &mut Dictionary, image_ids: &[ObjectId]) {
    let keys: Vec<Vec<u8>> = dict.iter().map(|(key, _)| key.clone()).collect();
    for key in keys {
        if let Ok(Object::Reference(id)) = dict.get(&key) {
            if image_ids.contains(id) {
                dict.remove(&key);
            }
        }
    }
}

fn redact_annotations(
    document: &mut Document,
    page_id: ObjectId,
    boxes: &[RedactionBox],
) -> Result<(), DeskError> {
    let annots_value = {
        let page = document
            .get_object(page_id)
            .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
        let dict = page
            .as_dict()
            .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
        match dict.get(b"Annots") {
            Err(_) => return Ok(()),
            Ok(value) => value.clone(),
        }
    };
    let (array_id, items) = match annots_value {
        Object::Array(items) => (None, items),
        Object::Reference(id) => {
            let items = document
                .get_object(id)
                .map_err(|_| DeskError::Pdf("Page annotations are not an array.".to_string()))?
                .as_array()
                .map_err(|_| DeskError::Pdf("Page annotations are not an array.".to_string()))?
                .clone();
            (Some(id), items)
        }
        _ => {
            return Err(DeskError::Pdf(
                "Page annotations are not an array.".to_string(),
            ));
        }
    };
    let mut kept = Vec::new();
    let mut remove_ids = Vec::new();
    for item in items {
        let id = item.as_reference().map_err(|_| {
            DeskError::Pdf("Page annotations are not an array.".to_string())
        })?;
        let rect = annotation_rect(document, id)?;
        if boxes.iter().any(|item| rects_intersect(&rect, item)) {
            if pdf_engine::reference_count(document, id) != 1 {
                return Err(DeskError::Pdf(
                    "Shared annotations are not redacted.".to_string(),
                ));
            }
            remove_ids.push(id);
        } else {
            kept.push(Object::Reference(id));
        }
    }
    let mut delete_ids = Vec::new();
    let mut seen = Vec::new();
    for id in &remove_ids {
        delete_ids.extend(annotation_parts(document, *id, &mut seen)?);
        delete_ids.push(*id);
    }
    write_annots(document, page_id, array_id, kept)?;
    for id in delete_ids {
        document.delete_object(id);
    }
    Ok(())
}

fn annotation_rect(document: &Document, id: ObjectId) -> Result<RedactionBox, DeskError> {
    let dict = document
        .get_object(id)
        .map_err(|_| DeskError::Pdf("Annotation rectangle is missing.".to_string()))?
        .as_dict()
        .map_err(|_| DeskError::Pdf("Annotation rectangle is missing.".to_string()))?;
    let rect = dict
        .get(b"Rect")
        .map_err(|_| DeskError::Pdf("Annotation rectangle is missing.".to_string()))?;
    let numbers = rect_numbers(document, rect)?;
    if numbers.len() != 4 {
        return Err(DeskError::Pdf(
            "Annotation rectangle is missing.".to_string(),
        ));
    }
    let (x0, x1) = ordered_pair(numbers[0], numbers[2]);
    let (y0, y1) = ordered_pair(numbers[1], numbers[3]);
    if x1 <= x0 || y1 <= y0 {
        return Err(DeskError::Pdf(
            "Annotation rectangle is missing.".to_string(),
        ));
    }
    Ok(RedactionBox {
        page: 0,
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    })
}

fn ordered_pair(left: f32, right: f32) -> (f32, f32) {
    if left <= right {
        (left, right)
    } else {
        (right, left)
    }
}

fn rect_numbers(document: &Document, object: &Object) -> Result<Vec<f32>, DeskError> {
    let items = match object {
        Object::Array(items) => items.clone(),
        Object::Reference(id) => document
            .get_object(*id)
            .map_err(|_| DeskError::Pdf("Annotation rectangle is missing.".to_string()))?
            .as_array()
            .map_err(|_| DeskError::Pdf("Annotation rectangle is missing.".to_string()))?
            .clone(),
        _ => {
            return Err(DeskError::Pdf(
                "Annotation rectangle is missing.".to_string(),
            ));
        }
    };
    let mut numbers = Vec::new();
    for item in items {
        numbers.push(
            number(&item).ok_or_else(|| {
                DeskError::Pdf("Annotation rectangle is missing.".to_string())
            })?,
        );
    }
    Ok(numbers)
}

fn annotation_parts(
    document: &Document,
    annot_id: ObjectId,
    seen: &mut Vec<ObjectId>,
) -> Result<Vec<ObjectId>, DeskError> {
    if seen.contains(&annot_id) {
        return Ok(Vec::new());
    }
    seen.push(annot_id);
    let dict = document
        .get_object(annot_id)
        .map_err(|_| DeskError::Pdf("Annotation rectangle is missing.".to_string()))?
        .as_dict()
        .map_err(|_| DeskError::Pdf("Annotation rectangle is missing.".to_string()))?
        .clone();
    let mut parts = Vec::new();
    if let Ok(value) = dict.get(b"AP") {
        collect_appearance(document, value, &mut parts)?;
    }
    if let Ok(Object::Reference(popup_id)) = dict.get(b"Popup") {
        if pdf_engine::reference_count(document, *popup_id) != 1 {
            return Err(DeskError::Pdf(
                "Shared annotations are not redacted.".to_string(),
            ));
        }
        let popup_parts = annotation_parts(document, *popup_id, seen)?;
        parts.extend(popup_parts);
        parts.push(*popup_id);
    }
    Ok(parts)
}

fn collect_appearance(
    document: &Document,
    object: &Object,
    parts: &mut Vec<ObjectId>,
) -> Result<(), DeskError> {
    match object {
        Object::Reference(id) => {
            if parts.contains(id) {
                return Ok(());
            }
            if pdf_engine::reference_count(document, *id) != 1 {
                return Err(DeskError::Pdf(
                    "Shared annotations are not redacted.".to_string(),
                ));
            }
            let nested = document
                .get_object(*id)
                .map_err(|_| DeskError::Pdf("Annotation appearance is missing.".to_string()))?
                .clone();
            match nested {
                Object::Stream(_) => parts.push(*id),
                Object::Dictionary(dict) => {
                    parts.push(*id);
                    for (_, value) in dict.iter() {
                        collect_appearance(document, value, parts)?;
                    }
                }
                Object::Array(items) => {
                    for item in items {
                        collect_appearance(document, &item, parts)?;
                    }
                }
                _ => {}
            }
            Ok(())
        }
        Object::Dictionary(dict) => {
            for (_, value) in dict.iter() {
                collect_appearance(document, value, parts)?;
            }
            Ok(())
        }
        Object::Array(items) => {
            for item in items {
                collect_appearance(document, item, parts)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn write_annots(
    document: &mut Document,
    page_id: ObjectId,
    array_id: Option<ObjectId>,
    kept: Vec<Object>,
) -> Result<(), DeskError> {
    if let Some(id) = array_id {
        if kept.is_empty() {
            document.delete_object(id);
        } else if let Ok(object) = document.get_object_mut(id) {
            *object = Object::Array(kept.clone());
        }
    }
    let page = document
        .get_object_mut(page_id)
        .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
    let dict = page
        .as_dict_mut()
        .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
    if kept.is_empty() {
        dict.remove(b"Annots");
    } else if array_id.is_some() {
        dict.set("Annots", Object::Reference(array_id.unwrap()));
    } else {
        dict.set("Annots", Object::Array(kept));
    }
    Ok(())
}

struct PropTarget {
    has_hidden: bool,
    shared_object: bool,
    object_id: Option<ObjectId>,
    resource_id: Option<ObjectId>,
    key: Vec<u8>,
}

fn scrub_property_resources(document: &mut Document, page_id: ObjectId) -> Result<(), DeskError> {
    if page_inherits_resources(document, page_id) {
        if let Some(resources) = pdf_engine::page_resource_dict(document, page_id) {
            if properties_have_hidden(document, &resources) {
                return Err(DeskError::Pdf(
                    "Shared marked content properties are not redacted.".to_string(),
                ));
            }
        }
        return Ok(());
    }
    let targets = property_targets(document, page_id)?;
    for target in targets {
        if !target.has_hidden {
            continue;
        }
        if target.shared_object {
            return Err(DeskError::Pdf(
                "Shared marked content properties are not redacted.".to_string(),
            ));
        }
        clear_property_target(document, page_id, &target)?;
    }
    Ok(())
}

fn properties_have_hidden(document: &Document, resources: &Dictionary) -> bool {
    let Ok(value) = resources.get(b"Properties") else {
        return false;
    };
    let entries = match value {
        Object::Dictionary(dict) => dict.iter().map(|(key, item)| (key.clone(), item.clone())).collect::<Vec<_>>(),
        Object::Reference(id) => document
            .get_object(*id)
            .and_then(Object::as_dict)
            .map(|dict| dict.iter().map(|(key, item)| (key.clone(), item.clone())).collect())
            .unwrap_or_default(),
        _ => return false,
    };
    entries.iter().any(|(_, item)| object_has_hidden(document, item))
}

fn object_has_hidden(document: &Document, object: &Object) -> bool {
    match object {
        Object::Dictionary(dict) => has_hidden_text(dict),
        Object::Reference(id) => document
            .get_object(*id)
            .ok()
            .and_then(|object| object.as_dict().ok())
            .map(has_hidden_text)
            .unwrap_or(false),
        _ => false,
    }
}

fn property_targets(document: &Document, page_id: ObjectId) -> Result<Vec<PropTarget>, DeskError> {
    let page = document
        .get_object(page_id)
        .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?
        .as_dict()
        .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
    let Some(resources_obj) = page.get(b"Resources").ok().cloned() else {
        return Ok(Vec::new());
    };
    let (resource_id, resources) = match resources_obj {
        Object::Dictionary(dict) => (None, dict),
        Object::Reference(id) => {
            let dict = document
                .get_object(id)
                .map_err(|_| DeskError::Pdf("Resource object is missing.".to_string()))?
                .as_dict()
                .map_err(|_| DeskError::Pdf("Resource object is not a dictionary.".to_string()))?
                .clone();
            (Some(id), dict)
        }
        _ => {
            return Err(DeskError::Pdf(
                "Page resources are not a dictionary.".to_string(),
            ));
        }
    };
    let Some(properties_obj) = resources.get(b"Properties").ok().cloned() else {
        return Ok(Vec::new());
    };
    let shared_resources = resource_id
        .map(|id| pdf_engine::reference_count(document, id) > 1)
        .unwrap_or(false);
    let entries = match properties_obj {
        Object::Dictionary(dict) => dict
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect::<Vec<_>>(),
        Object::Reference(id) => document
            .get_object(id)
            .map_err(|_| DeskError::Pdf("Marked content properties are not a dictionary.".to_string()))?
            .as_dict()
            .map_err(|_| DeskError::Pdf("Marked content properties are not a dictionary.".to_string()))?
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        _ => {
            return Err(DeskError::Pdf(
                "Marked content properties are not a dictionary.".to_string(),
            ));
        }
    };
    let mut targets = Vec::new();
    for (key, value) in entries {
        match value {
            Object::Dictionary(dict) => targets.push(PropTarget {
                has_hidden: has_hidden_text(&dict),
                shared_object: shared_resources,
                object_id: None,
                resource_id,
                key,
            }),
            Object::Reference(id) => targets.push(PropTarget {
                has_hidden: object_has_hidden(document, &Object::Reference(id)),
                shared_object: shared_resources || pdf_engine::reference_count(document, id) != 1,
                object_id: Some(id),
                resource_id,
                key,
            }),
            _ => {}
        }
    }
    Ok(targets)
}

fn clear_property_target(
    document: &mut Document,
    page_id: ObjectId,
    target: &PropTarget,
) -> Result<(), DeskError> {
    if let Some(id) = target.object_id {
        let object = document
            .get_object_mut(id)
            .map_err(|_| DeskError::Pdf("Marked content properties are not a dictionary.".to_string()))?;
        let dict = object.as_dict_mut().map_err(|_| {
            DeskError::Pdf("Marked content properties are not a dictionary.".to_string())
        })?;
        clear_hidden_text(dict);
        return Ok(());
    }
    let properties = mutable_properties(document, page_id, target.resource_id)?;
    if let Ok(Object::Dictionary(dict)) = properties.get_mut(&target.key) {
        clear_hidden_text(dict);
    }
    Ok(())
}

fn mutable_properties<'a>(
    document: &'a mut Document,
    page_id: ObjectId,
    resource_id: Option<ObjectId>,
) -> Result<&'a mut Dictionary, DeskError> {
    let resources = if let Some(id) = resource_id {
        document
            .get_object_mut(id)
            .map_err(|_| DeskError::Pdf("Resource object is missing.".to_string()))?
            .as_dict_mut()
            .map_err(|_| DeskError::Pdf("Resource object is not a dictionary.".to_string()))?
    } else {
        let page = document
            .get_object_mut(page_id)
            .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
        let dict = page
            .as_dict_mut()
            .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
        match dict.get_mut(b"Resources") {
            Ok(Object::Dictionary(resources)) => resources,
            _ => {
                return Err(DeskError::Pdf(
                    "Page resources are not a dictionary.".to_string(),
                ));
            }
        }
    };
    match resources.get_mut(b"Properties") {
        Ok(Object::Dictionary(properties)) => Ok(properties),
        Ok(Object::Reference(_)) => Err(DeskError::Pdf(
            "Marked content properties are not a dictionary.".to_string(),
        )),
        _ => Err(DeskError::Pdf(
            "Marked content properties are not a dictionary.".to_string(),
        )),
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
    use crate::licensing::{license_public_key, EVAL_KEY_EXPIRED, EVAL_KEY_UNEXPIRED};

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

    #[test]
    fn rotated_text_is_limited_to_runs_that_meet_a_box() {
        let content = b"q 1 0 0 1 100 600 cm 2 0 0 2 0 0 cm BT /F1 12 Tf 0 0 Td (SCALED) Tj ET Q\nBT /F1 12 Tf 0 1 -1 0 400 120 Tm (TURNKEEP) Tj ET\nBT /F1 12 Tf 0 1 -1 0 100 720 Tm (TURNSECRET) Tj ET\nBT /F1 12 Tf 72 100 Td (PLAINKEEP) Tj ET";
        let boxes = [
            RedactionBox {
                page: 1,
                x: 90.0,
                y: 590.0,
                width: 170.0,
                height: 40.0,
            },
            RedactionBox {
                page: 1,
                x: 60.0,
                y: 700.0,
                width: 80.0,
                height: 150.0,
            },
        ];
        let hits = text_inside_boxes(content, &boxes).expect("hits");
        assert_eq!(
            hits,
            vec!["SCALED".to_string(), "TURNSECRET".to_string()]
        );
        let far_only = text_inside_boxes(
            content,
            &[RedactionBox {
                page: 1,
                x: 10.0,
                y: 10.0,
                width: 20.0,
                height: 20.0,
            }],
        )
        .expect("far");
        assert!(far_only.is_empty());
    }

    #[test]
    fn redaction_removes_masks_notes_and_actual_text() {
        let mut document = Document::with_version("1.4");
        let pages_id = document.new_object_id();
        let page_id = document.new_object_id();
        let font_id = document.add_object(lopdf::dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica"
        });
        let mask_id = document.add_object(lopdf::Stream::new(
            lopdf::dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8
            },
            b"MASKSECRET".to_vec(),
        ));
        let mut image = lopdf::Stream::new(
            lopdf::dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8
            },
            b"IMGSECRET".to_vec(),
        );
        image.dict.set("SMask", Object::Reference(mask_id));
        let image_id = document.add_object(image);
        let content = b"BT /F1 12 Tf 72 720 Td (Hello) Tj ET\n/Span <</ActualText (SECRETNOTE)>> BDC\nBT /F1 12 Tf 72 100 Td (KEEPWORD) Tj ET\nEMC\nq 40 0 0 20 80 710 cm /Im1 Do Q";
        let content_id = document.add_object(lopdf::Stream::new(
            lopdf::dictionary!(),
            content.to_vec(),
        ));
        let appearance = document.add_object(lopdf::Stream::new(
            lopdf::dictionary!(),
            b"BT /F1 8 Tf (APPEARSECRET) Tj ET".to_vec(),
        ));
        let mut appearance_dict = Dictionary::new();
        appearance_dict.set("N", Object::Reference(appearance));
        let mut secret_note = Dictionary::new();
        secret_note.set("Type", "Annot");
        secret_note.set("Subtype", "Text");
        secret_note.set("Contents", Object::string_literal("SECRETNOTE-ANN"));
        secret_note.set(
            "Rect",
            Object::Array(vec![60.into(), 710.into(), 180.into(), 740.into()]),
        );
        secret_note.set("AP", Object::Dictionary(appearance_dict));
        let secret_id = document.add_object(secret_note);
        let mut keep_note = Dictionary::new();
        keep_note.set("Type", "Annot");
        keep_note.set("Subtype", "Text");
        keep_note.set("Contents", Object::string_literal("KEEPNOTE"));
        keep_note.set(
            "Rect",
            Object::Array(vec![10.into(), 10.into(), 30.into(), 30.into()]),
        );
        let keep_id = document.add_object(keep_note);
        let mut fonts = Dictionary::new();
        fonts.set("F1", Object::Reference(font_id));
        let mut xobjects = Dictionary::new();
        xobjects.set("Im1", Object::Reference(image_id));
        let mut resources = Dictionary::new();
        resources.set("Font", Object::Dictionary(fonts));
        resources.set("XObject", Object::Dictionary(xobjects));
        let mut page = Dictionary::new();
        page.set("Type", "Page");
        page.set("Parent", Object::Reference(pages_id));
        page.set(
            "MediaBox",
            Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()]),
        );
        page.set("Contents", Object::Reference(content_id));
        page.set("Resources", Object::Dictionary(resources));
        page.set(
            "Annots",
            Object::Array(vec![
                Object::Reference(secret_id),
                Object::Reference(keep_id),
            ]),
        );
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
        let mut input = Vec::new();
        document.save_to(&mut input).expect("fixture");

        let redacted = redact_pdf_bytes(
            &input,
            EVAL_KEY_UNEXPIRED,
            RedactionSpec {
                boxes: vec![RedactionBox {
                    page: 1,
                    x: 60.0,
                    y: 700.0,
                    width: 140.0,
                    height: 50.0,
                }],
                reason: "Account number".to_string(),
            },
        )
        .expect("redact");
        assert!(!contains_marker(&redacted.bytes, b"Hello"));
        assert!(!contains_marker(&redacted.bytes, b"SECRETNOTE"));
        assert!(!contains_marker(&redacted.bytes, b"SECRETNOTE-ANN"));
        assert!(!contains_marker(&redacted.bytes, b"APPEARSECRET"));
        assert!(!contains_marker(&redacted.bytes, b"IMGSECRET"));
        assert!(!contains_marker(&redacted.bytes, b"MASKSECRET"));
        assert!(contains_marker(&redacted.bytes, b"KEEPWORD"));
        assert!(contains_marker(&redacted.bytes, b"KEEPNOTE"));
        let certificate = certificate_pdf(&redacted.attestation).expect("certificate");
        let verified = verify_certificate_pdf(&certificate, &redacted.bytes).expect("verify");
        assert_eq!(verified.detail, "Signature matches.");
    }

    #[test]
    fn form_xobjects_are_checked_against_the_box() {
        let input = form_redaction_pdf();
        let spec = RedactionSpec {
            boxes: vec![
                RedactionBox {
                    page: 1,
                    x: 60.0,
                    y: 690.0,
                    width: 250.0,
                    height: 140.0,
                },
                RedactionBox {
                    page: 1,
                    x: 90.0,
                    y: 590.0,
                    width: 170.0,
                    height: 40.0,
                },
            ],
            reason: "Account number".to_string(),
        };
        let expired = redact_pdf_bytes(&input, EVAL_KEY_EXPIRED, spec.clone()).unwrap_err();
        assert_eq!(expired.to_string(), "License key expired.");
        let redacted = redact_pdf_bytes(&input, EVAL_KEY_UNEXPIRED, spec.clone()).expect("redact");
        let repeated = redact_pdf_bytes(&input, EVAL_KEY_UNEXPIRED, spec).expect("redact again");
        assert_eq!(repeated.bytes, redacted.bytes);
        assert_eq!(redacted.attestation.payload.algorithm, "Ed25519");
        assert_eq!(
            redacted.attestation.payload.output_sha256,
            crate::pdf_engine::sha256_hex(&redacted.bytes)
        );
        for marker in [
            "TURNSECRET",
            "SCALED",
            "FORMSECRET",
            "FORMTURN",
            "NESTSECRET",
            "NESTHIDDEN",
            "FORMHIDDEN",
            "IMGINBOX",
        ] {
            assert!(!contains_marker(&redacted.bytes, marker.as_bytes()), "{marker}");
        }
        for marker in ["TURNKEEP", "PLAINKEEP", "FORMKEEP", "FORMSPIN", "IMGOUTBOX"] {
            assert!(contains_marker(&redacted.bytes, marker.as_bytes()), "{marker}");
        }
        let certificate = certificate_pdf(&redacted.attestation).expect("certificate");
        let verified = verify_certificate_pdf(&certificate, &redacted.bytes).expect("verify");
        assert_eq!(verified.detail, "Signature matches.");
    }

    #[test]
    fn unreadable_and_dual_form_placements_are_rejected() {
        let spec = RedactionSpec {
            boxes: vec![RedactionBox {
                page: 1,
                x: 60.0,
                y: 690.0,
                width: 200.0,
                height: 80.0,
            }],
            reason: "Account number".to_string(),
        };
        let unreadable = redact_pdf_bytes(&unreadable_form_pdf(), EVAL_KEY_UNEXPIRED, spec.clone())
            .unwrap_err();
        assert_eq!(
            unreadable.to_string(),
            "Form XObject content cannot be read."
        );
        let both = redact_pdf_bytes(&dual_form_pdf(), EVAL_KEY_UNEXPIRED, spec).unwrap_err();
        assert_eq!(
            both.to_string(),
            "A form XObject is drawn both inside and outside a redaction box."
        );
    }

    fn form_redaction_pdf() -> Vec<u8> {
        let mut document = Document::with_version("1.4");
        let font_id = add_font(&mut document);
        let secret_image = add_image(&mut document, b"IMGINBOX");
        let keep_image = add_image(&mut document, b"IMGOUTBOX");
        let inner = add_form(
            &mut document,
            b"/Span <</ActualText (NESTHIDDEN)>> BDC\nBT /F1 12 Tf 4 4 Td (NESTSECRET) Tj ET\nEMC",
            font_resources(font_id),
            [0, 0, 160, 40],
        );
        let mut near_resources = font_resources(font_id);
        let mut near_xobjects = Dictionary::new();
        near_xobjects.set("Inner", Object::Reference(inner));
        near_xobjects.set("ImSecret", Object::Reference(secret_image));
        near_resources.set("XObject", Object::Dictionary(near_xobjects));
        let near = add_form(
            &mut document,
            b"BT /F1 12 Tf 8 8 Td (FORMSECRET) Tj ET\nBT /F1 12 Tf 0 1 -1 0 12 12 Tm (FORMTURN) Tj ET\nq 30 0 0 20 10 10 cm /ImSecret Do Q\n/Inner Do",
            near_resources,
            [0, 0, 220, 120],
        );
        let mut far_resources = font_resources(font_id);
        let mut far_xobjects = Dictionary::new();
        far_xobjects.set("ImKeep", Object::Reference(keep_image));
        far_resources.set("XObject", Object::Dictionary(far_xobjects));
        let far = add_form(
            &mut document,
            b"/Span <</ActualText (FORMHIDDEN)>> BDC\nBT /F1 12 Tf 0 1 -1 0 4 4 Tm (FORMSPIN) Tj ET\nEMC\nBT /F1 12 Tf 4 4 Td (FORMKEEP) Tj ET\nq 10 0 0 10 4 4 cm /ImKeep Do Q",
            far_resources,
            [0, 0, 200, 120],
        );
        let mut resources = font_resources(font_id);
        let mut xobjects = Dictionary::new();
        xobjects.set("Near", Object::Reference(near));
        xobjects.set("Far", Object::Reference(far));
        resources.set("XObject", Object::Dictionary(xobjects));
        let content = b"q 1 0 0 1 100 600 cm 2 0 0 2 0 0 cm BT /F1 12 Tf 0 0 Td (SCALED) Tj ET Q\nBT /F1 12 Tf 0 1 -1 0 400 120 Tm (TURNKEEP) Tj ET\nBT /F1 12 Tf 0 1 -1 0 100 720 Tm (TURNSECRET) Tj ET\nBT /F1 12 Tf 72 100 Td (PLAINKEEP) Tj ET\nq 1 0 0 1 70 700 cm /Near Do Q\nq 1 0 0 1 380 80 cm /Far Do Q";
        save_page(&mut document, content.to_vec(), resources)
    }

    fn unreadable_form_pdf() -> Vec<u8> {
        let mut document = Document::with_version("1.4");
        let font_id = add_font(&mut document);
        let mut dict = Dictionary::new();
        dict.set("Type", "XObject");
        dict.set("Subtype", "Form");
        dict.set(
            "BBox",
            Object::Array(vec![0.into(), 0.into(), 80.into(), 40.into()]),
        );
        dict.set("Matrix", Object::Array(vec![1.into(), 0.into()]));
        dict.set("Resources", Object::Dictionary(font_resources(font_id)));
        let form_id = document.add_object(lopdf::Stream::new(
            dict,
            b"BT /F1 12 Tf 4 4 Td (BADFORM) Tj ET".to_vec(),
        ));
        let mut resources = font_resources(font_id);
        let mut xobjects = Dictionary::new();
        xobjects.set("Bad", Object::Reference(form_id));
        resources.set("XObject", Object::Dictionary(xobjects));
        save_page(
            &mut document,
            b"BT /F1 12 Tf 72 100 Td (PLAINKEEP) Tj ET\nq 1 0 0 1 70 700 cm /Bad Do Q".to_vec(),
            resources,
        )
    }

    fn dual_form_pdf() -> Vec<u8> {
        let mut document = Document::with_version("1.4");
        let font_id = add_font(&mut document);
        let form_id = add_form(
            &mut document,
            b"BT /F1 12 Tf 4 4 Td (BOTHWORD) Tj ET",
            font_resources(font_id),
            [0, 0, 120, 30],
        );
        let mut resources = font_resources(font_id);
        let mut xobjects = Dictionary::new();
        xobjects.set("Fm1", Object::Reference(form_id));
        resources.set("XObject", Object::Dictionary(xobjects));
        save_page(
            &mut document,
            b"q 1 0 0 1 70 700 cm /Fm1 Do Q\nq 1 0 0 1 70 80 cm /Fm1 Do Q".to_vec(),
            resources,
        )
    }

    fn add_font(document: &mut Document) -> ObjectId {
        document.add_object(lopdf::dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica"
        })
    }

    fn font_resources(font_id: ObjectId) -> Dictionary {
        let mut fonts = Dictionary::new();
        fonts.set("F1", Object::Reference(font_id));
        let mut resources = Dictionary::new();
        resources.set("Font", Object::Dictionary(fonts));
        resources
    }

    fn add_image(document: &mut Document, bytes: &[u8]) -> ObjectId {
        document.add_object(lopdf::Stream::new(
            lopdf::dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8
            },
            bytes.to_vec(),
        ))
    }

    fn add_form(
        document: &mut Document,
        content: &[u8],
        resources: Dictionary,
        bbox: [i32; 4],
    ) -> ObjectId {
        let mut dict = Dictionary::new();
        dict.set("Type", "XObject");
        dict.set("Subtype", "Form");
        dict.set("FormType", 1);
        dict.set(
            "BBox",
            Object::Array(vec![
                bbox[0].into(),
                bbox[1].into(),
                bbox[2].into(),
                bbox[3].into(),
            ]),
        );
        dict.set("Resources", Object::Dictionary(resources));
        document.add_object(lopdf::Stream::new(dict, content.to_vec()))
    }

    fn save_page(document: &mut Document, content: Vec<u8>, resources: Dictionary) -> Vec<u8> {
        let pages_id = document.new_object_id();
        let page_id = document.new_object_id();
        let content_id = document.add_object(lopdf::Stream::new(Dictionary::new(), content));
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
        document.save_to(&mut bytes).expect("pdf");
        bytes
    }

    fn contains_marker(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|window| window == needle)
    }
}
