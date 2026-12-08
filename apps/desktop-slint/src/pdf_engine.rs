use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, StringFormat};
use sha2::{Digest, Sha256};
use std::path::Path;

/// Lowercase SHA-256 hex shared by the production desk.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

pub fn load_pdf_bytes(bytes: &[u8]) -> Result<Document, String> {
    Document::load_mem(bytes).map_err(|err| format!("Could not read the PDF: {err}"))
}

/// Plain content of one page. Streams are joined in order with a newline between them.
pub fn plain_page_content(document: &Document, page_id: ObjectId) -> Result<Vec<u8>, String> {
    let mut content = Vec::new();
    for id in document.get_page_contents(page_id) {
        let object = document
            .get_object(id)
            .map_err(|err| format!("Could not read page content: {err}"))?;
        let stream = object
            .as_stream()
            .map_err(|_| "Could not read page content.".to_string())?;
        let plain = stream
            .get_plain_content()
            .map_err(|err| format!("Could not read page content: {err}"))?;
        if !content.is_empty() && !content.ends_with(b"\n") {
            content.push(b'\n');
        }
        content.extend_from_slice(&plain);
    }
    Ok(content)
}

/// Page resources, or the inherited resources when the page does not set its own.
pub fn page_resource_dict(document: &Document, mut page_id: ObjectId) -> Option<Dictionary> {
    for _ in 0..8 {
        let dict = document.get_object(page_id).ok()?.as_dict().ok()?.clone();
        if let Ok(resources) = dict.get(b"Resources") {
            return match resources {
                Object::Dictionary(resources) => Some(resources.clone()),
                Object::Reference(id) => document.get_object(*id).ok()?.as_dict().ok().cloned(),
                _ => None,
            };
        }
        page_id = dict.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XObjectKind {
    Missing,
    NotIndirect,
    Image(ObjectId),
    Form(ObjectId),
    Other(ObjectId),
}

pub fn xobject_kind(document: &Document, page_id: ObjectId, name: &str) -> XObjectKind {
    let Some(resources) = page_resource_dict(document, page_id) else {
        return XObjectKind::Missing;
    };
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

pub fn recompute_max_id(document: &mut Document) {
    document.max_id = document
        .objects
        .keys()
        .map(|(id, _generation)| *id)
        .max()
        .unwrap_or(0);
}

pub fn get_page_count(path: &Path) -> Result<usize, lopdf::Error> {
    let doc = Document::load(path)?;
    Ok(doc.get_pages().len())
}

pub fn stamp_pdf(
    in_path: &Path,
    out_path: &Path,
    prefix: &str,
    start_num: i32,
    padding: usize,
    auto_shrink: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut doc = Document::load(in_path)?;
    // Extract ObjectIds from values(), preserving physical page order
    let pages: Vec<lopdf::ObjectId> = doc.get_pages().values().copied().collect();
    let mut current_bates = start_num;

    for page_id in pages {
        let bates_text = format!("{}{:0width$}", prefix, current_bates, width = padding);
        current_bates += 1;

        let mut prepend_stream_opt = None;
        if auto_shrink {
            // Affine matrix: scale 95%, translate Y +36pt (0.5 in upward shift)
            let prepend_ops = vec![
                Operation::new("q", vec![]),
                Operation::new(
                    "cm",
                    vec![
                        0.95.into(),
                        0.0.into(),
                        0.0.into(),
                        0.95.into(),
                        0.0.into(),
                        36.0.into(),
                    ],
                ),
            ];
            let prepend_content = Content {
                operations: prepend_ops,
            }
            .encode()?;
            prepend_stream_opt = Some(doc.add_object(Object::Stream(lopdf::Stream::new(
                lopdf::Dictionary::new(),
                prepend_content,
            ))));
        }

        // Bates stamp text stream
        let mut append_ops = Vec::new();
        if auto_shrink {
            append_ops.push(Operation::new("Q", vec![]));
        }
        append_ops.extend(vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"Helvetica".to_vec()), 10.into()]),
            Operation::new("Td", vec![460.0.into(), 18.0.into()]),
            Operation::new(
                "Tj",
                vec![Object::String(
                    bates_text.into_bytes(),
                    StringFormat::Literal,
                )],
            ),
            Operation::new("ET", vec![]),
        ]);
        let append_content = Content {
            operations: append_ops,
        }
        .encode()?;
        let append_stream = doc.add_object(Object::Stream(lopdf::Stream::new(
            lopdf::Dictionary::new(),
            append_content,
        )));

        if let Ok(page_obj) = doc.get_object_mut(page_id) {
            if let Ok(dict) = page_obj.as_dict_mut() {
                match dict.get(b"Contents") {
                    Ok(Object::Array(ref arr)) => {
                        let mut new_arr = Vec::new();
                        if let Some(prep) = prepend_stream_opt {
                            new_arr.push(Object::Reference(prep));
                        }
                        new_arr.extend(arr.clone());
                        new_arr.push(Object::Reference(append_stream));
                        dict.set("Contents", Object::Array(new_arr));
                    }
                    Ok(Object::Reference(orig_ref)) => {
                        let mut new_arr = Vec::new();
                        if let Some(prep) = prepend_stream_opt {
                            new_arr.push(Object::Reference(prep));
                        }
                        new_arr.push(Object::Reference(*orig_ref));
                        new_arr.push(Object::Reference(append_stream));
                        dict.set("Contents", Object::Array(new_arr));
                    }
                    _ => {
                        dict.set("Contents", Object::Reference(append_stream));
                    }
                }
            }
        }
    }

    doc.save(out_path)?;
    Ok(())
}

/// Write the document with a classic cross-reference table.
///
/// The table writer keeps object numbers stable when the same bytes are loaded and saved again.
pub fn save_pdf_bytes(doc: &mut Document) -> Result<Vec<u8>, std::io::Error> {
    doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    Ok(bytes)
}
