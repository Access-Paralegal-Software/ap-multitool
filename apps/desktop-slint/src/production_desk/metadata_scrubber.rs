//! Metadata scrubber.
//!
//! Removes document-info keys, XMP metadata, piece info, and page modification dates.
//! An existing file identifier is replaced with a fixed cleared value.
//! The work stays in memory and in the caller-supplied output. No socket is opened.
//! The audit helper copies the scrub digests into a local record.
//! Input and output digests use a second byte count before the report is returned.
//! Author: Alan Woodyard.

use crate::licensing;
use crate::pdf_engine;
use lopdf::{Dictionary, Document, Object, ObjectId, StringFormat};
use serde::{Deserialize, Serialize};

use super::{ActorRole, AuditEntry, DeskError, ProcessingMode};

const CLEARED_DATE: &[u8] = b"D:19700101000000Z";
const CLEARED_DATE_TEXT: &str = "D:19700101000000Z";
const CLEARED_ID_BYTES: [u8; 16] = [0u8; 16];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrubReport {
    pub input_sha256: String,
    pub output_sha256: String,
    pub stripped_fields: Vec<String>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrubbedPdf {
    pub bytes: Vec<u8>,
    pub report: ScrubReport,
}

pub fn scrub_pdf_bytes(input: &[u8], license_key: &str) -> Result<ScrubbedPdf, DeskError> {
    super::require_module(license_key, licensing::MODULE_METADATA_SCRUBBER)?;
    let input_sha256 = super::checked_sha256(input)?;
    let mut document = Document::load_mem(input)
        .map_err(|err| DeskError::Pdf(format!("Could not read the PDF: {err}")))?;
    let stripped_fields = scrub_document(&mut document)?;
    let bytes = pdf_engine::save_pdf_bytes(&mut document)
        .map_err(|err| DeskError::Pdf(format!("Could not write the PDF: {err}")))?;
    let output_sha256 = super::checked_sha256(&bytes)?;
    let summary = build_summary(&input_sha256, &output_sha256, &stripped_fields);
    Ok(ScrubbedPdf {
        bytes,
        report: ScrubReport {
            input_sha256,
            output_sha256,
            stripped_fields,
            summary,
        },
    })
}

fn scrub_document(document: &mut Document) -> Result<Vec<String>, DeskError> {
    if document.trailer.has(b"Encrypt") {
        return Err(DeskError::Pdf(
            "Encrypted PDFs are not scrubbed.".to_string(),
        ));
    }

    let previous_info = clone_info_dict(document);
    let xmp_ids = xmp_stream_ids(document);
    let mut stripped = Vec::new();
    if !xmp_ids.is_empty() {
        stripped.push("XMP".to_string());
    }
    for id in xmp_ids {
        delete_exclusive_tree(document, id)?;
    }
    recompute_max_id(document);
    stripped.extend(install_clean_info(document, previous_info));
    if strip_metadata_keys(document) && !stripped.iter().any(|field| field == "XMP") {
        stripped.push("XMP".to_string());
    }
    stripped.extend(strip_piece_info(document)?);
    if strip_last_modified(document) {
        stripped.push("LastModified".to_string());
    }
    if clear_file_id(document) {
        stripped.push("ID".to_string());
    }
    recompute_max_id(document);
    canonicalize_trailer(document)?;
    stripped.sort();
    stripped.dedup();
    Ok(stripped)
}

fn clone_info_dict(document: &Document) -> Option<Dictionary> {
    let object = match document.trailer.get(b"Info").ok()? {
        Object::Reference(id) => document.get_object(*id).ok()?,
        other => other,
    };
    object.as_dict().ok().cloned()
}

fn install_clean_info(document: &mut Document, previous: Option<Dictionary>) -> Vec<String> {
    let mut stripped = Vec::new();
    match &previous {
        Some(dict) => {
            for (key, _) in dict.iter() {
                if key == b"CreationDate" || key == b"ModDate" {
                    continue;
                }
                stripped.push(format!("Info:{}", String::from_utf8_lossy(key)));
            }
            if !is_cleared_date(dict, b"CreationDate") {
                stripped.push("Info:CreationDate".to_string());
            }
            if !is_cleared_date(dict, b"ModDate") {
                stripped.push("Info:ModDate".to_string());
            }
        }
        None => {
            stripped.push("Info:CreationDate".to_string());
            stripped.push("Info:ModDate".to_string());
        }
    }

    let mut clean = Dictionary::new();
    clean.set("CreationDate", Object::string_literal(CLEARED_DATE));
    clean.set("ModDate", Object::string_literal(CLEARED_DATE));
    let clean_obj = Object::Dictionary(clean);

    match document.trailer.get(b"Info").ok().cloned() {
        Some(Object::Reference(id)) if document.has_object(id) => {
            document.set_object(id, clean_obj);
        }
        _ => {
            let id = document.add_object(clean_obj);
            document.trailer.set("Info", Object::Reference(id));
        }
    }
    stripped
}

fn is_cleared_date(dict: &Dictionary, key: &[u8]) -> bool {
    match dict.get(key) {
        Ok(Object::String(bytes, _)) => bytes.as_slice() == CLEARED_DATE,
        _ => false,
    }
}

fn xmp_stream_ids(document: &Document) -> Vec<ObjectId> {
    let mut referenced = Vec::new();
    collect_metadata_refs_in_dict(&document.trailer, &mut referenced);
    for object in document.objects.values() {
        collect_metadata_refs_in_value(object, &mut referenced);
    }

    let mut ids = Vec::new();
    for (id, object) in &document.objects {
        let referenced_target = referenced.contains(id);
        if is_xmp_stream(object) || referenced_target {
            ids.push(*id);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn is_xmp_stream(object: &Object) -> bool {
    let Object::Stream(stream) = object else {
        return false;
    };
    stream.dict.type_is(b"Metadata") || is_xml_subtype(&stream.dict)
}

fn is_xml_subtype(dict: &Dictionary) -> bool {
    match dict.get(b"Subtype").and_then(Object::as_name) {
        Ok(name) => name == b"XML",
        Err(_) => false,
    }
}

fn collect_metadata_refs_in_dict(dict: &Dictionary, refs: &mut Vec<ObjectId>) {
    if let Ok(value) = dict.get(b"Metadata") {
        push_ref_ids(value, refs);
    }
    for (key, value) in dict.iter() {
        if key == b"Metadata" {
            continue;
        }
        collect_metadata_refs_in_value(value, refs);
    }
}

fn collect_metadata_refs_in_value(object: &Object, refs: &mut Vec<ObjectId>) {
    match object {
        Object::Dictionary(dict) => collect_metadata_refs_in_dict(dict, refs),
        Object::Array(items) => {
            for item in items {
                collect_metadata_refs_in_value(item, refs);
            }
        }
        Object::Stream(stream) => collect_metadata_refs_in_dict(&stream.dict, refs),
        _ => {}
    }
}

fn push_ref_ids(object: &Object, refs: &mut Vec<ObjectId>) {
    match object {
        Object::Reference(id) => refs.push(*id),
        Object::Array(items) => {
            for item in items {
                push_ref_ids(item, refs);
            }
        }
        _ => {}
    }
}

fn strip_metadata_keys(document: &mut Document) -> bool {
    let mut removed = strip_dict_metadata(&mut document.trailer);
    for object in document.objects.values_mut() {
        removed |= strip_value_metadata(object);
    }
    removed
}

fn strip_dict_metadata(dict: &mut Dictionary) -> bool {
    let removed_here = dict.remove(b"Metadata").is_some();
    let keys: Vec<Vec<u8>> = dict.iter().map(|(key, _)| key.clone()).collect();
    let mut removed_child = false;
    for key in keys {
        if let Ok(value) = dict.get_mut(&key) {
            removed_child |= strip_value_metadata(value);
        }
    }
    removed_here || removed_child
}

fn strip_value_metadata(object: &mut Object) -> bool {
    match object {
        Object::Dictionary(dict) => strip_dict_metadata(dict),
        Object::Array(items) => {
            let mut removed = false;
            for item in items {
                removed |= strip_value_metadata(item);
            }
            removed
        }
        Object::Stream(stream) => strip_dict_metadata(&mut stream.dict),
        _ => false,
    }
}

fn strip_piece_info(document: &mut Document) -> Result<Vec<String>, DeskError> {
    let ids = piece_info_ids(document);
    if ids.is_empty() && !piece_info_inline(document) {
        return Ok(Vec::new());
    }
    for id in ids {
        delete_exclusive_tree(document, id)?;
    }
    remove_piece_keys(document);
    Ok(vec!["PieceInfo".to_string()])
}

fn piece_info_ids(document: &Document) -> Vec<ObjectId> {
    let mut ids = Vec::new();
    collect_key_refs(&Object::Dictionary(document.trailer.clone()), b"PieceInfo", &mut ids);
    for object in document.objects.values() {
        collect_key_refs(object, b"PieceInfo", &mut ids);
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn piece_info_inline(document: &Document) -> bool {
    dict_has_inline_key(&document.trailer, b"PieceInfo")
        || document.objects.values().any(|object| object_has_inline_key(object, b"PieceInfo"))
}

fn collect_key_refs(object: &Object, key: &[u8], ids: &mut Vec<ObjectId>) {
    match object {
        Object::Dictionary(dict) => collect_key_refs_dict(dict, key, ids),
        Object::Stream(stream) => collect_key_refs_dict(&stream.dict, key, ids),
        Object::Array(items) => {
            for item in items {
                collect_key_refs(item, key, ids);
            }
        }
        _ => {}
    }
}

fn collect_key_refs_dict(dict: &Dictionary, key: &[u8], ids: &mut Vec<ObjectId>) {
    if let Ok(value) = dict.get(key) {
        push_ref_ids(value, ids);
    }
    for (child_key, value) in dict.iter() {
        if child_key == key {
            continue;
        }
        collect_key_refs(value, key, ids);
    }
}

fn object_has_inline_key(object: &Object, key: &[u8]) -> bool {
    match object {
        Object::Dictionary(dict) => dict_has_inline_key(dict, key),
        Object::Stream(stream) => dict_has_inline_key(&stream.dict, key),
        Object::Array(items) => items.iter().any(|item| object_has_inline_key(item, key)),
        _ => false,
    }
}

fn dict_has_inline_key(dict: &Dictionary, key: &[u8]) -> bool {
    let here = match dict.get(key) {
        Ok(Object::Reference(_)) => false,
        Ok(_) => true,
        Err(_) => false,
    };
    here || dict.iter().any(|(child_key, value)| {
        child_key != key && object_has_inline_key(value, key)
    })
}

fn remove_piece_keys(document: &mut Document) {
    remove_key_everywhere(&mut document.trailer, b"PieceInfo");
    for object in document.objects.values_mut() {
        remove_key_in_value(object, b"PieceInfo");
    }
}

fn strip_last_modified(document: &mut Document) -> bool {
    let mut removed = remove_key_everywhere(&mut document.trailer, b"LastModified");
    for object in document.objects.values_mut() {
        removed |= remove_key_in_value(object, b"LastModified");
    }
    removed
}

fn remove_key_everywhere(dict: &mut Dictionary, key: &[u8]) -> bool {
    let removed_here = dict.remove(key).is_some();
    let keys: Vec<Vec<u8>> = dict.iter().map(|(child, _)| child.clone()).collect();
    let mut removed_child = false;
    for child in keys {
        if let Ok(value) = dict.get_mut(&child) {
            removed_child |= remove_key_in_value(value, key);
        }
    }
    removed_here || removed_child
}

fn remove_key_in_value(object: &mut Object, key: &[u8]) -> bool {
    match object {
        Object::Dictionary(dict) => remove_key_everywhere(dict, key),
        Object::Array(items) => {
            let mut removed = false;
            for item in items {
                removed |= remove_key_in_value(item, key);
            }
            removed
        }
        Object::Stream(stream) => remove_key_everywhere(&mut stream.dict, key),
        _ => false,
    }
}

fn delete_exclusive_tree(document: &mut Document, id: ObjectId) -> Result<(), DeskError> {
    let mut pending = Vec::new();
    let mut seen = Vec::new();
    collect_exclusive(document, id, &mut pending, &mut seen)?;
    for id in pending.into_iter().rev() {
        document.delete_object(id);
    }
    Ok(())
}

fn collect_exclusive(
    document: &Document,
    id: ObjectId,
    pending: &mut Vec<ObjectId>,
    seen: &mut Vec<ObjectId>,
) -> Result<(), DeskError> {
    if seen.contains(&id) {
        return Ok(());
    }
    seen.push(id);
    if pdf_engine::reference_count(document, id) > 1 {
        return Err(DeskError::Pdf(
            "Shared metadata objects are not scrubbed.".to_string(),
        ));
    }
    let children = object_child_refs(document, id);
    for child in children {
        collect_exclusive(document, child, pending, seen)?;
    }
    pending.push(id);
    Ok(())
}

fn object_child_refs(document: &Document, id: ObjectId) -> Vec<ObjectId> {
    let mut refs = Vec::new();
    if let Ok(object) = document.get_object(id) {
        collect_direct_refs(object, &mut refs);
    }
    refs.sort_unstable();
    refs.dedup();
    refs
}

fn collect_direct_refs(object: &Object, refs: &mut Vec<ObjectId>) {
    match object {
        Object::Reference(id) => refs.push(*id),
        Object::Array(items) => {
            for item in items {
                collect_direct_refs(item, refs);
            }
        }
        Object::Dictionary(dict) => {
            for (_, value) in dict.iter() {
                collect_direct_refs(value, refs);
            }
        }
        Object::Stream(stream) => {
            for (_, value) in stream.dict.iter() {
                collect_direct_refs(value, refs);
            }
        }
        _ => {}
    }
}

fn clear_file_id(document: &mut Document) -> bool {
    let Some(file_id) = document.trailer.get(b"ID").ok().cloned() else {
        return false;
    };
    if id_is_cleared(&file_id) {
        return false;
    }
    document.trailer.set("ID", cleared_file_id());
    true
}

fn cleared_file_id() -> Object {
    Object::Array(vec![
        Object::String(CLEARED_ID_BYTES.to_vec(), StringFormat::Hexadecimal),
        Object::String(CLEARED_ID_BYTES.to_vec(), StringFormat::Hexadecimal),
    ])
}

fn id_is_cleared(object: &Object) -> bool {
    let Object::Array(items) = object else {
        return false;
    };
    items.len() == 2 && items.iter().all(id_string_is_cleared)
}

fn id_string_is_cleared(object: &Object) -> bool {
    match object {
        Object::String(bytes, _) => bytes.as_slice() == CLEARED_ID_BYTES,
        _ => false,
    }
}

fn recompute_max_id(document: &mut Document) {
    document.max_id = document
        .objects
        .keys()
        .map(|(id, _generation)| *id)
        .max()
        .unwrap_or(0);
}

fn canonicalize_trailer(document: &mut Document) -> Result<(), DeskError> {
    let root = document
        .trailer
        .get(b"Root")
        .map_err(|_| DeskError::Pdf("PDF catalog is missing.".to_string()))?
        .clone();
    let info = document
        .trailer
        .get(b"Info")
        .map_err(|_| DeskError::Pdf("PDF info dictionary is missing.".to_string()))?
        .clone();
    let file_id = document.trailer.get(b"ID").ok().cloned();
    let mut trailer = Dictionary::new();
    trailer.set("Size", i64::from(document.max_id) + 1);
    trailer.set("Root", root);
    trailer.set("Info", info);
    if let Some(file_id) = file_id {
        trailer.set("ID", file_id);
    }
    document.trailer = trailer;
    document.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    Ok(())
}

pub fn audit_for_scrub(
    report: &ScrubReport,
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
        &report.output_sha256,
        mode,
    )
}

fn build_summary(input_sha256: &str, output_sha256: &str, stripped_fields: &[String]) -> String {
    let fields = if stripped_fields.is_empty() {
        "none".to_string()
    } else {
        stripped_fields.join(", ")
    };
    format!(
        "Metadata scrubber report\nInput SHA-256: {input_sha256}\nOutput SHA-256: {output_sha256}\nStripped fields: {fields}\nCreationDate: {CLEARED_DATE_TEXT}\nModDate: {CLEARED_DATE_TEXT}"
    )
}

#[cfg(test)]
fn sha256_hex(bytes: &[u8]) -> String {
    crate::pdf_engine::sha256_hex(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::licensing::{EVAL_KEY_EXPIRED, EVAL_KEY_UNEXPIRED};
    use crate::production_desk::{ActorRole, ProcessingMode};

    fn sample_pdf(include_metadata: bool) -> Vec<u8> {
        let mut document = Document::with_version("1.4");
        let pages_id = document.new_object_id();
        let page_id = document.new_object_id();
        let content_id = document.new_object_id();
        let font_id = document.new_object_id();

        document.set_object(
            font_id,
            lopdf::dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica"
            },
        );
        document.set_object(
            content_id,
            lopdf::Stream::new(
                lopdf::dictionary!(),
                b"BT /F1 12 Tf 72 720 Td (Hello) Tj ET".to_vec(),
            ),
        );

        let mut resources = Dictionary::new();
        let mut fonts = Dictionary::new();
        fonts.set("F1", Object::Reference(font_id));
        resources.set("Font", fonts);
        let mut page = Dictionary::new();
        page.set("Type", "Page");
        page.set("Parent", Object::Reference(pages_id));
        page.set(
            "MediaBox",
            Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()]),
        );
        page.set("Contents", Object::Reference(content_id));
        page.set("Resources", resources);
        document.set_object(page_id, page);

        let mut pages = Dictionary::new();
        pages.set("Type", "Pages");
        pages.set("Kids", Object::Array(vec![Object::Reference(page_id)]));
        pages.set("Count", 1);
        document.set_object(pages_id, pages);

        let mut catalog = Dictionary::new();
        catalog.set("Type", "Catalog");
        catalog.set("Pages", Object::Reference(pages_id));
        if include_metadata {
            let xmp = b"<?xpacket begin=\"\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\"><dc:creator>Jane Doe</dc:creator></rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>";
            let meta_id = document.add_object(lopdf::Stream::new(
                lopdf::dictionary! {
                    "Type" => "Metadata",
                    "Subtype" => "XML"
                },
                xmp.to_vec(),
            ));
            catalog.set("Metadata", Object::Reference(meta_id));
        }
        let catalog_id = document.add_object(catalog);
        document.trailer.set("Root", Object::Reference(catalog_id));

        if include_metadata {
            let mut info = Dictionary::new();
            info.set("Title", Object::string_literal("Secret Title"));
            info.set("Author", Object::string_literal("Jane Doe"));
            info.set("Subject", Object::string_literal("Case file"));
            info.set("Keywords", Object::string_literal("alpha, beta"));
            info.set("Creator", Object::string_literal("Word"));
            info.set("Producer", Object::string_literal("Acrobat"));
            info.set("Trapped", "False");
            info.set("CustomMatter", Object::string_literal("hidden"));
            info.set("CreationDate", Object::string_literal("D:20200101120000Z"));
            info.set("ModDate", Object::string_literal("D:20240615101112Z"));
            let info_id = document.add_object(info);
            document.trailer.set("Info", Object::Reference(info_id));
        }

        document.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).expect("sample pdf");
        bytes
    }

    fn assert_same_bytes(left: &[u8], right: &[u8]) {
        if left == right {
            return;
        }
        let mismatch = left
            .iter()
            .zip(right.iter())
            .position(|(left_byte, right_byte)| left_byte != right_byte);
        panic!(
            "pdf bytes differ: left {} right {} first mismatch {:?}",
            left.len(),
            right.len(),
            mismatch
        );
    }

    #[test]
    fn rejects_keys_before_using_pdf_bytes() {
        let err = scrub_pdf_bytes(b"not a pdf", "not-a-key").unwrap_err();
        assert_eq!(err.to_string(), "License key is not valid.");
        let err = scrub_pdf_bytes(b"not a pdf", EVAL_KEY_EXPIRED).unwrap_err();
        assert_eq!(err.to_string(), "License key expired.");
    }

    #[test]
    fn strips_metadata_updates_digests_and_is_idempotent() {
        let input = sample_pdf(true);
        let once = scrub_pdf_bytes(&input, EVAL_KEY_UNEXPIRED).expect("scrub");
        assert_eq!(once.report.input_sha256, sha256_hex(&input));
        assert_eq!(once.report.output_sha256, sha256_hex(&once.bytes));
        assert_ne!(once.report.input_sha256, once.report.output_sha256);
        assert_eq!(once.report.input_sha256.len(), 64);
        assert_eq!(
            once.report.stripped_fields,
            vec![
                "Info:Author".to_string(),
                "Info:CreationDate".to_string(),
                "Info:Creator".to_string(),
                "Info:CustomMatter".to_string(),
                "Info:Keywords".to_string(),
                "Info:ModDate".to_string(),
                "Info:Producer".to_string(),
                "Info:Subject".to_string(),
                "Info:Title".to_string(),
                "Info:Trapped".to_string(),
                "XMP".to_string(),
            ]
        );
        assert!(once.report.summary.contains(&once.report.output_sha256));
        assert!(once.bytes.windows(5).any(|window| window == b"Hello"));
        assert!(!once.bytes.windows(8).any(|window| window == b"Jane Doe"));
        assert!(!once
            .bytes
            .windows(12)
            .any(|window| window == b"Secret Title"));
        assert!(!once.bytes.windows(8).any(|window| window == b"xpacket"));
        assert!(once
            .bytes
            .windows(CLEARED_DATE.len())
            .any(|window| window == CLEARED_DATE));

        let loaded = Document::load_mem(&once.bytes).expect("reload");
        assert_eq!(loaded.get_pages().len(), 1);
        assert!(loaded.catalog().expect("catalog").get(b"Metadata").is_err());
        let info_id = loaded.trailer.get(b"Info").unwrap().as_reference().unwrap();
        let info = loaded.get_object(info_id).unwrap().as_dict().unwrap();
        let keys: Vec<String> = info
            .iter()
            .map(|(key, _)| String::from_utf8_lossy(key).into_owned())
            .collect();
        assert_eq!(
            keys,
            vec!["CreationDate".to_string(), "ModDate".to_string()]
        );
        for object in loaded.objects.values() {
            if let Object::Stream(stream) = object {
                assert!(!stream.dict.type_is(b"Metadata"));
                assert!(!is_xml_subtype(&stream.dict));
            }
        }

        let again = scrub_pdf_bytes(&input, EVAL_KEY_UNEXPIRED).expect("repeat");
        assert_eq!(again.report, once.report);
        assert_same_bytes(&again.bytes, &once.bytes);

        let second = scrub_pdf_bytes(&once.bytes, EVAL_KEY_UNEXPIRED).expect("second");
        assert!(second.report.stripped_fields.is_empty());
        assert_eq!(second.report.input_sha256, once.report.output_sha256);
        assert_eq!(second.report.output_sha256, once.report.output_sha256);
        assert_same_bytes(&second.bytes, &once.bytes);
        assert!(second.report.summary.contains("Stripped fields: none"));

        let third = scrub_pdf_bytes(&second.bytes, EVAL_KEY_UNEXPIRED).expect("third");
        assert_eq!(third.report.stripped_fields, second.report.stripped_fields);
        assert_same_bytes(&third.bytes, &second.bytes);
    }

    #[test]
    fn scrub_removes_piece_info_dates_and_file_id() {
        let mut input = sample_pdf(true);
        let mut document = Document::load_mem(&input).unwrap();
        let mut piece = Dictionary::new();
        piece.set("Private", Object::string_literal("PIECE-SECRET-MARKER"));
        let piece_id = document.add_object(piece);
        let root_id = document.trailer.get(b"Root").unwrap().as_reference().unwrap();
        document
            .get_object_mut(root_id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("PieceInfo", Object::Reference(piece_id));
        let page_id = *document.get_pages().get(&1).unwrap();
        document
            .get_object_mut(page_id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("LastModified", Object::string_literal("D:19991231235959Z"));
        document.trailer.set(
            "ID",
            Object::Array(vec![
                Object::string_literal("ORIGINAL-FILE-ID!!"),
                Object::string_literal("ORIGINAL-FILE-ID!!"),
            ]),
        );
        input.clear();
        document.save_to(&mut input).unwrap();

        let once = scrub_pdf_bytes(&input, EVAL_KEY_UNEXPIRED).expect("scrub");
        assert!(once.report.stripped_fields.iter().any(|field| field == "PieceInfo"));
        assert!(once.report.stripped_fields.iter().any(|field| field == "LastModified"));
        assert!(once.report.stripped_fields.iter().any(|field| field == "ID"));
        assert!(!once.bytes.windows(19).any(|window| window == b"PIECE-SECRET-MARKER"));
        assert!(!once.bytes.windows(18).any(|window| window == b"ORIGINAL-FILE-ID!!"));
        assert!(!once.bytes.windows(16).any(|window| window == b"D:19991231235959Z"));
        assert!(once.bytes.windows(32).any(|window| window == b"00000000000000000000000000000000"));

        let second = scrub_pdf_bytes(&once.bytes, EVAL_KEY_UNEXPIRED).expect("second");
        assert!(second.report.stripped_fields.is_empty());
        assert_same_bytes(&second.bytes, &once.bytes);
    }

    #[test]
    fn refuses_encrypted_trailer() {
        let mut bytes = sample_pdf(false);
        let mut document = Document::load_mem(&bytes).unwrap();
        document.trailer.set("Encrypt", Object::Reference((1, 0)));
        document.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        bytes.clear();
        document.save_to(&mut bytes).unwrap();
        let err = scrub_pdf_bytes(&bytes, EVAL_KEY_UNEXPIRED).unwrap_err();
        assert_eq!(err.to_string(), "Encrypted PDFs are not scrubbed.");
    }

    #[test]
    fn scrub_audit_records_mode_and_digests() {
        let input = sample_pdf(true);
        let scrubbed = scrub_pdf_bytes(&input, EVAL_KEY_UNEXPIRED).expect("scrub");
        let strict = audit_for_scrub(
            &scrubbed.report,
            "ada-01",
            ActorRole::Paralegal,
            "ACME-100",
            ProcessingMode::StrictLocalZeroEgress,
        )
        .expect("strict");
        let shared = audit_for_scrub(
            &scrubbed.report,
            "ada-01",
            ActorRole::Paralegal,
            "ACME-100",
            ProcessingMode::ConvenienceShared,
        )
        .expect("shared");
        assert_eq!(strict.input_sha256, scrubbed.report.input_sha256);
        assert_eq!(strict.output_sha256, scrubbed.report.output_sha256);
        assert_eq!(strict.actor_id, "ada-01");
        assert_eq!(strict.role, ActorRole::Paralegal);
        assert_eq!(strict.matter_id, "ACME-100");
        assert_eq!(strict.mode, ProcessingMode::StrictLocalZeroEgress);
        assert_eq!(shared.mode, ProcessingMode::ConvenienceShared);
        assert_ne!(strict, shared);
        assert_eq!(
            audit_for_scrub(
                &scrubbed.report,
                "ada-01",
                ActorRole::Paralegal,
                "ACME-100",
                ProcessingMode::StrictLocalZeroEgress,
            )
            .expect("repeat")
            .input_sha256,
            strict.input_sha256
        );
    }
}
