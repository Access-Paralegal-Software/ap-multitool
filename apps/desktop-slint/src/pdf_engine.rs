//! PDF helpers and SHA-256 file digests for the desktop workstation.
//!
//! Streaming digests and file read-back come from bosun-core.
//! The desk keeps its own byte-count wording when a second read differs.
//! Author: Alan Woodyard.

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, StringFormat};
use std::io::Read;
use std::path::Path;

/// Lowercase SHA-256 hex and the number of bytes that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamDigest {
    pub sha256_hex: String,
    pub byte_count: u64,
}

/// Lowercase SHA-256 hex shared by the production desk.
pub fn sha256_hex(bytes: &[u8]) -> String {
    bosun_core::hash_bytes(bytes)
        .expect("SHA-256 of these bytes")
        .hex
}

/// SHA-256 of every byte returned by the reader, counted while hashing.
///
/// Each read asks for 64 KiB. The digest comes from bosun-core.
pub fn stream_sha256_digest<R: Read>(mut reader: R) -> std::io::Result<StreamDigest> {
    let mut collected = Vec::new();
    let mut chunk = [0u8; bosun_core::CHUNK_BYTES];
    loop {
        let read = reader.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        collected.extend_from_slice(&chunk[..read]);
    }
    bosun_core::hash_bytes(&collected)
        .map(stream_digest)
        .map_err(invalid_hash)
}

/// Require the second read to return the same number of bytes as the hashed read.
pub fn confirm_read_back_count(hashed_count: u64, read_back_count: u64) -> Result<(), String> {
    if hashed_count == read_back_count {
        Ok(())
    } else {
        Err(format!(
            "Hashed byte count {hashed_count}. Read-back byte count {read_back_count}."
        ))
    }
}

/// Hash the first reader, then count bytes from the second reader.
///
/// A different count is rejected before the digest is returned.
pub fn hash_reader_with_read_back<R, S>(
    hashed_reader: R,
    read_back_reader: S,
) -> Result<StreamDigest, String>
where
    R: Read,
    S: Read,
{
    let digest = stream_sha256_digest(hashed_reader).map_err(read_error)?;
    let read_back_count = count_reader_bytes(read_back_reader).map_err(read_error)?;
    confirm_read_back_count(digest.byte_count, read_back_count)?;
    Ok(digest)
}

/// Hash an in-memory buffer and require the second buffer to be the same bytes.
///
/// A different length reports the two counts. Equal length with different bytes is rejected
/// before the digest is returned.
pub(crate) fn hash_bytes_with_read_back(
    bytes: &[u8],
    read_back: &[u8],
) -> Result<StreamDigest, String> {
    if bytes.len() != read_back.len() {
        confirm_read_back_count(bytes.len() as u64, read_back.len() as u64)?;
    }
    if bytes != read_back {
        return Err("Read-back bytes do not match the hashed bytes.".to_string());
    }
    bosun_core::hash_bytes(bytes)
        .map(stream_digest)
        .map_err(|err| err.to_string())
}

/// Hash a file in 64 KiB chunks, then read it again and require the same byte count.
pub(crate) fn hash_file_sha256(path: &Path) -> Result<StreamDigest, String> {
    match bosun_core::hash_file(path) {
        Ok(digest) => Ok(stream_digest(digest)),
        Err(bosun_core::Sha256Error::ByteCountMismatch { hashed, read_back }) => Err(format!(
            "Hashed byte count {hashed}. Read-back byte count {read_back}."
        )),
        Err(err) => Err(format!("Could not read the file: {err}")),
    }
}

fn stream_digest(digest: bosun_core::Sha256Digest) -> StreamDigest {
    StreamDigest {
        sha256_hex: digest.hex,
        byte_count: digest.bytes,
    }
}

fn count_reader_bytes<R: Read>(mut reader: R) -> std::io::Result<u64> {
    let mut chunk = [0u8; bosun_core::CHUNK_BYTES];
    let mut byte_count = 0u64;
    loop {
        let read = reader.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        byte_count = byte_count.checked_add(read as u64).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "File is too large to hash.",
            )
        })?;
    }
    Ok(byte_count)
}

fn invalid_hash(err: bosun_core::Sha256Error) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string())
}

fn read_error(err: std::io::Error) -> String {
    format!("Could not read the file: {err}")
}

pub fn load_pdf_bytes(bytes: &[u8]) -> Result<Document, String> {
    Document::load_mem(bytes).map_err(|err| format!("Could not read the PDF: {err}"))
}

/// Decode a PDF text string. A UTF-16 byte order mark selects that encoding.
///
/// Other bytes are kept as a lossy byte string. Callers that measure glyph width still use
/// the original bytes.
pub fn decode_pdf_text(bytes: &[u8]) -> String {
    if let Some(text) = decode_utf16(bytes) {
        return text;
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn decode_utf16(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 2 {
        return None;
    }
    let units = if bytes[0] == 0xfe && bytes[1] == 0xff {
        utf16_units(bytes, true)
    } else if bytes[0] == 0xff && bytes[1] == 0xfe {
        utf16_units(bytes, false)
    } else {
        return None;
    };
    Some(String::from_utf16_lossy(&units))
}

fn utf16_units(bytes: &[u8], big_endian: bool) -> Vec<u16> {
    let mut units = Vec::new();
    let mut index = 2;
    while index + 1 < bytes.len() {
        let pair = if big_endian {
            u16::from_be_bytes([bytes[index], bytes[index + 1]])
        } else {
            u16::from_le_bytes([bytes[index], bytes[index + 1]])
        };
        units.push(pair);
        index += 2;
    }
    units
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

/// Count indirect references to one object in the trailer and the body.
pub fn reference_count(document: &Document, id: ObjectId) -> usize {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Cursor, Read};

    const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const LONG_SHA256: &str = "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1";

    #[test]
    fn stream_sha256_digest_matches_known_vectors() {
        let empty = stream_sha256_digest(Cursor::new(b"")).unwrap();
        assert_eq!(empty.byte_count, 0);
        assert_eq!(empty.sha256_hex, EMPTY_SHA256);
        assert_eq!(empty.sha256_hex, sha256_hex(b""));

        let one_byte = stream_sha256_digest(ByteChunks {
            data: b"abc",
            offset: 0,
            limit: 1,
        })
        .unwrap();
        assert_eq!(one_byte.byte_count, 3);
        assert_eq!(one_byte.sha256_hex, ABC_SHA256);
        assert_eq!(one_byte.sha256_hex, sha256_hex(b"abc"));

        let long = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        let chunked = stream_sha256_digest(ByteChunks {
            data: long,
            offset: 0,
            limit: 3,
        })
        .unwrap();
        assert_eq!(chunked.byte_count, long.len() as u64);
        assert_eq!(chunked.sha256_hex, LONG_SHA256);
        assert_eq!(chunked.sha256_hex, sha256_hex(long));
    }

    #[test]
    fn read_back_detects_a_short_second_read() {
        let err =
            hash_reader_with_read_back(Cursor::new(b"abcd"), Cursor::new(b"abc")).unwrap_err();
        assert_eq!(err, "Hashed byte count 4. Read-back byte count 3.");
        assert_eq!(
            confirm_read_back_count(4, 3).unwrap_err(),
            "Hashed byte count 4. Read-back byte count 3."
        );

        let digest = hash_reader_with_read_back(Cursor::new(b"abc"), Cursor::new(b"abc")).unwrap();
        assert_eq!(digest.byte_count, 3);
        assert_eq!(digest.sha256_hex, ABC_SHA256);

        let path = std::env::temp_dir().join(format!(
            "ap-stream-sha-{}-{}.bin",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::write(&path, b"abc").unwrap();
        let file_digest = hash_file_sha256(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(file_digest.byte_count, 3);
        assert_eq!(file_digest.sha256_hex, ABC_SHA256);
    }

    #[test]
    fn read_back_byte_count_mismatch_is_deterministic() {
        let sample = b"desk-read-back";
        let short =
            hash_reader_with_read_back(Cursor::new(&sample[..]), Cursor::new(&sample[..13]))
                .unwrap_err();
        assert_eq!(short, "Hashed byte count 14. Read-back byte count 13.");
        assert_eq!(
            confirm_read_back_count(14, 13).unwrap_err(),
            "Hashed byte count 14. Read-back byte count 13."
        );

        let long =
            hash_reader_with_read_back(Cursor::new(&sample[..]), Cursor::new(b"desk-read-back-x"))
                .unwrap_err();
        assert_eq!(long, "Hashed byte count 14. Read-back byte count 16.");

        let empty_second =
            hash_reader_with_read_back(Cursor::new(&sample[..]), Cursor::new(b"")).unwrap_err();
        assert_eq!(
            empty_second,
            "Hashed byte count 14. Read-back byte count 0."
        );

        let empty_first =
            hash_reader_with_read_back(Cursor::new(b""), Cursor::new(&sample[..1])).unwrap_err();
        assert_eq!(empty_first, "Hashed byte count 0. Read-back byte count 1.");

        let slice_mismatch =
            hash_bytes_with_read_back(sample, &sample[..sample.len() - 1]).unwrap_err();
        assert_eq!(
            slice_mismatch,
            "Hashed byte count 14. Read-back byte count 13."
        );
        let slice_match = hash_bytes_with_read_back(sample, sample).unwrap();
        assert_eq!(slice_match.byte_count, sample.len() as u64);
        assert_eq!(slice_match.sha256_hex, sha256_hex(sample));
        let mut same_length = *sample;
        same_length[0] = b'x';
        assert_eq!(
            hash_bytes_with_read_back(sample, &same_length).unwrap_err(),
            "Read-back bytes do not match the hashed bytes."
        );

        let matched = hash_reader_with_read_back(
            ByteChunks {
                data: sample,
                offset: 0,
                limit: 2,
            },
            ByteChunks {
                data: sample,
                offset: 0,
                limit: 5,
            },
        )
        .unwrap();
        assert_eq!(matched.byte_count, sample.len() as u64);
        assert_eq!(matched.sha256_hex, sha256_hex(sample));
        confirm_read_back_count(matched.byte_count, matched.byte_count).unwrap();

        let failed = hash_reader_with_read_back(Cursor::new(sample), FailRead).unwrap_err();
        assert_eq!(failed, "Could not read the file: short device");
    }

    struct FailRead;

    impl Read for FailRead {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short device"))
        }
    }

    struct ByteChunks<'a> {
        data: &'a [u8],
        offset: usize,
        limit: usize,
    }

    impl Read for ByteChunks<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.offset >= self.data.len() {
                return Ok(0);
            }
            let remaining = self.data.len() - self.offset;
            let take = remaining.min(self.limit).min(buf.len());
            buf[..take].copy_from_slice(&self.data[self.offset..self.offset + take]);
            self.offset += take;
            Ok(take)
        }
    }
}
