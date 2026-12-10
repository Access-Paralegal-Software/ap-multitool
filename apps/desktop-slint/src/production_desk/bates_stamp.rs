//! Bates stamping and production index.
//!
//! Numbers use the prefix, the zero-padded start, and the suffix.
//! Index rows carry the page range, the output path, and SHA-256 digests.
//! Rows are ordered by source name, output path, Bates start, and input SHA-256.
//! Digests are checked with a second byte count before a row is kept.
//! Stamping checks the Ed25519 production desk key before it reads the PDF.
//! A page that inherits resources keeps those resources when the Bates font is added.
//! Author: Alan Woodyard.

use crate::licensing;
use crate::pdf_engine;
use lopdf::{Dictionary, Document, Object, ObjectId};
use serde::{Deserialize, Serialize};

use super::{ActorRole, AuditEntry, DeskError, ProcessingMode};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatesConfig {
    pub prefix: String,
    pub start_number: u32,
    pub padding: u8,
    pub suffix: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRange {
    pub first_page: u32,
    pub last_page: u32,
}

impl PageRange {
    pub fn new(first_page: u32, last_page: u32) -> Result<Self, DeskError> {
        if first_page == 0 || last_page < first_page {
            return Err(DeskError::Invalid(
                "Page range must start at page 1 or later and end on or after the first page."
                    .to_string(),
            ));
        }
        Ok(Self {
            first_page,
            last_page,
        })
    }

    pub fn count(self) -> u32 {
        self.last_page - self.first_page + 1
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductionIndexRow {
    pub source_name: String,
    pub output_path: String,
    pub output_name: String,
    pub page_first: u32,
    pub page_last: u32,
    pub page_count: u32,
    pub bates_start: String,
    pub bates_end: String,
    pub input_sha256: String,
    pub output_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductionManifest {
    pub prefix: String,
    pub suffix: String,
    pub start_number: u32,
    pub padding: u8,
    pub rows: Vec<ProductionIndexRow>,
    pub manifest_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatesJob {
    pub seat: String,
    pub config: BatesConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StampedPdf {
    pub bytes: Vec<u8>,
    pub row: ProductionIndexRow,
}

pub struct StampSource<'a> {
    pub source_name: &'a str,
    pub output_path: &'a str,
    pub bytes: &'a [u8],
    pub page_range: Option<PageRange>,
}

#[derive(Debug)]
pub struct ProductionSet {
    pub files: Vec<StampedPdf>,
    pub manifest: ProductionManifest,
}

pub fn authorize_bates(config: BatesConfig, license_key: &str) -> Result<BatesJob, DeskError> {
    let entitlement = super::require_module(license_key, licensing::MODULE_BATES_STAMP)?;
    validate_config(&config)?;
    Ok(BatesJob {
        seat: entitlement.claims.seat,
        config,
    })
}

pub fn format_bates(prefix: &str, number: u32, padding: u8, suffix: &str) -> String {
    format!("{prefix}{number:0width$}{suffix}", width = padding as usize)
}

pub fn index_row(
    config: &BatesConfig,
    source_name: &str,
    page_range: PageRange,
    output_path: &str,
    input_sha256: &str,
    output_sha256: &str,
) -> Result<ProductionIndexRow, DeskError> {
    validate_config(config)?;
    validate_source_name(source_name)?;
    validate_output_path(output_path)?;
    super::require_sha256(input_sha256)?;
    super::require_sha256(output_sha256)?;
    let page_range = PageRange::new(page_range.first_page, page_range.last_page)?;
    let page_count = page_range.count();
    let end_number = config
        .start_number
        .checked_add(page_count - 1)
        .ok_or_else(|| DeskError::Invalid("Bates end number is too large.".to_string()))?;
    Ok(ProductionIndexRow {
        source_name: source_name.to_string(),
        output_path: output_path.to_string(),
        output_name: output_file_name(output_path).to_string(),
        page_first: page_range.first_page,
        page_last: page_range.last_page,
        page_count,
        bates_start: format_bates(
            &config.prefix,
            config.start_number,
            config.padding,
            &config.suffix,
        ),
        bates_end: format_bates(&config.prefix, end_number, config.padding, &config.suffix),
        input_sha256: input_sha256.to_string(),
        output_sha256: output_sha256.to_string(),
    })
}

pub fn order_index_rows(rows: &mut [ProductionIndexRow]) {
    rows.sort_by(|left, right| {
        left.source_name
            .cmp(&right.source_name)
            .then_with(|| left.output_path.cmp(&right.output_path))
            .then_with(|| left.bates_start.cmp(&right.bates_start))
            .then_with(|| left.input_sha256.cmp(&right.input_sha256))
    });
}

pub fn manifest_for(
    job: &BatesJob,
    mut rows: Vec<ProductionIndexRow>,
) -> Result<ProductionManifest, DeskError> {
    validate_config(&job.config)?;
    order_index_rows(&mut rows);
    for row in &rows {
        if !row_matches(&job.config, row) {
            return Err(DeskError::Invalid(
                "Index row does not match the Bates config.".to_string(),
            ));
        }
    }
    let manifest_sha256 = manifest_digest(&job.config, &rows)?;
    Ok(ProductionManifest {
        prefix: job.config.prefix.clone(),
        suffix: job.config.suffix.clone(),
        start_number: job.config.start_number,
        padding: job.config.padding,
        rows,
        manifest_sha256,
    })
}

pub fn verify_manifest(manifest: &ProductionManifest) -> Result<(), DeskError> {
    let mut ordered = manifest.rows.clone();
    order_index_rows(&mut ordered);
    if ordered != manifest.rows {
        return Err(DeskError::Invalid(
            "Production index order is not canonical.".to_string(),
        ));
    }
    let config = BatesConfig {
        prefix: manifest.prefix.clone(),
        start_number: manifest.start_number,
        padding: manifest.padding,
        suffix: manifest.suffix.clone(),
    };
    let digest = manifest_digest(&config, &manifest.rows)?;
    if digest != manifest.manifest_sha256 {
        return Err(DeskError::Invalid(
            "Production index digest does not match the rows.".to_string(),
        ));
    }
    Ok(())
}

pub fn canonical_manifest_bytes(config: &BatesConfig, rows: &[ProductionIndexRow]) -> Vec<u8> {
    let mut body = String::new();
    body.push_str("prefix=");
    body.push_str(&config.prefix);
    body.push('\n');
    body.push_str("suffix=");
    body.push_str(&config.suffix);
    body.push('\n');
    body.push_str("start=");
    body.push_str(&config.start_number.to_string());
    body.push('\n');
    body.push_str("padding=");
    body.push_str(&config.padding.to_string());
    body.push('\n');
    for row in rows {
        body.push_str(&row.source_name);
        body.push('\t');
        body.push_str(&row.output_path);
        body.push('\t');
        body.push_str(&row.output_name);
        body.push('\t');
        body.push_str(&row.page_first.to_string());
        body.push('\t');
        body.push_str(&row.page_last.to_string());
        body.push('\t');
        body.push_str(&row.page_count.to_string());
        body.push('\t');
        body.push_str(&row.bates_start);
        body.push('\t');
        body.push_str(&row.bates_end);
        body.push('\t');
        body.push_str(&row.input_sha256);
        body.push('\t');
        body.push_str(&row.output_sha256);
        body.push('\n');
    }
    body.into_bytes()
}

pub fn stamp_pdf_bytes(
    input: &[u8],
    license_key: &str,
    config: BatesConfig,
    source_name: &str,
    output_path: &str,
    page_range: Option<PageRange>,
) -> Result<StampedPdf, DeskError> {
    let job = authorize_bates(config, license_key)?;
    stamp_authorized(&job.config, input, source_name, output_path, page_range)
}

pub fn stamp_set(
    sources: &[StampSource<'_>],
    license_key: &str,
    config: BatesConfig,
) -> Result<ProductionSet, DeskError> {
    let job = authorize_bates(config, license_key)?;
    if sources.is_empty() {
        return Err(DeskError::Invalid(
            "Production set needs at least one document.".to_string(),
        ));
    }

    let mut planned = Vec::with_capacity(sources.len());
    for source in sources {
        planned.push(Planned {
            source_name: source.source_name.to_string(),
            output_path: source.output_path.to_string(),
            bytes: source.bytes,
            page_range: source.page_range,
            input_sha256: sha256_hex(source.bytes),
        });
    }
    planned.sort_by(|left, right| {
        left.source_name
            .cmp(&right.source_name)
            .then_with(|| left.output_path.cmp(&right.output_path))
            .then_with(|| left.input_sha256.cmp(&right.input_sha256))
    });
    for item in &planned {
        validate_source_name(&item.source_name)?;
        validate_output_path(&item.output_path)?;
    }
    for pair in planned.windows(2) {
        if pair[0].output_path == pair[1].output_path {
            return Err(DeskError::Invalid(
                "Output paths in a production set must be unique.".to_string(),
            ));
        }
    }

    let mut next_number = job.config.start_number;
    let mut files = Vec::with_capacity(planned.len());
    for item in &planned {
        let mut config = job.config.clone();
        config.start_number = next_number;
        let stamped = stamp_authorized(
            &config,
            item.bytes,
            &item.source_name,
            &item.output_path,
            item.page_range,
        )?;
        next_number = next_number
            .checked_add(stamped.row.page_count)
            .ok_or_else(|| DeskError::Invalid("Bates end number is too large.".to_string()))?;
        files.push(stamped);
    }

    let rows = files.iter().map(|file| file.row.clone()).collect();
    let manifest = manifest_for(&job, rows)?;
    Ok(ProductionSet { files, manifest })
}

/// Confirm the row digests against the input and output buffers.
///
/// A short read-back fails before the caller writes the stamped file.
pub fn confirm_index_digests(
    row: &ProductionIndexRow,
    input: &[u8],
    input_read_back: &[u8],
    output: &[u8],
    output_read_back: &[u8],
) -> Result<(), DeskError> {
    let input_sha256 = super::checked_sha256_read_back(input, input_read_back)?;
    let output_sha256 = super::checked_sha256_read_back(output, output_read_back)?;
    if input_sha256 != row.input_sha256 || output_sha256 != row.output_sha256 {
        return Err(DeskError::Invalid(
            "Production index digest does not match the files.".to_string(),
        ));
    }
    Ok(())
}

pub fn audit_for_stamp(
    row: &ProductionIndexRow,
    actor_id: &str,
    role: ActorRole,
    matter_id: &str,
    mode: ProcessingMode,
) -> Result<AuditEntry, DeskError> {
    super::make_audit_entry(
        actor_id,
        role,
        matter_id,
        &row.input_sha256,
        &row.output_sha256,
        mode,
    )
}

pub fn write_stamped_file(path: &str, bytes: &[u8]) -> Result<(), DeskError> {
    validate_output_path(path)?;
    super::commit_local_bytes(path, bytes, bytes)
}

struct Planned<'a> {
    source_name: String,
    output_path: String,
    bytes: &'a [u8],
    page_range: Option<PageRange>,
    input_sha256: String,
}

fn stamp_authorized(
    config: &BatesConfig,
    input: &[u8],
    source_name: &str,
    output_path: &str,
    page_range: Option<PageRange>,
) -> Result<StampedPdf, DeskError> {
    validate_config(config)?;
    validate_source_name(source_name)?;
    validate_output_path(output_path)?;
    let input_sha256 = super::checked_sha256(input)?;
    let mut document = Document::load_mem(input)
        .map_err(|err| DeskError::Pdf(format!("Could not read the PDF: {err}")))?;
    if document.trailer.has(b"Encrypt") {
        return Err(DeskError::Pdf(
            "Encrypted PDFs are not stamped.".to_string(),
        ));
    }

    let pages: Vec<(u32, ObjectId)> = document.get_pages().into_iter().collect();
    let page_count = u32::try_from(pages.len())
        .map_err(|_| DeskError::Pdf("PDF has too many pages.".to_string()))?;
    let range = resolve_range(page_count, page_range)?;
    let font_id = add_font(&mut document);
    let mut number = config.start_number;
    for (page_number, page_id) in pages {
        if page_number < range.first_page || page_number > range.last_page {
            continue;
        }
        let label = format_bates(&config.prefix, number, config.padding, &config.suffix);
        let stream_id = add_stamp_stream(&mut document, &label);
        ensure_font(&mut document, page_id, font_id)?;
        append_stamp_stream(&mut document, page_id, stream_id)?;
        number = number
            .checked_add(1)
            .ok_or_else(|| DeskError::Invalid("Bates end number is too large.".to_string()))?;
    }

    let bytes = pdf_engine::save_pdf_bytes(&mut document)
        .map_err(|err| DeskError::Pdf(format!("Could not write the PDF: {err}")))?;
    let output_sha256 = super::checked_sha256(&bytes)?;
    let row = index_row(
        config,
        source_name,
        range,
        output_path,
        &input_sha256,
        &output_sha256,
    )?;
    Ok(StampedPdf { bytes, row })
}

fn resolve_range(page_count: u32, requested: Option<PageRange>) -> Result<PageRange, DeskError> {
    if page_count == 0 {
        return Err(DeskError::Pdf("PDF has no pages.".to_string()));
    }
    let range = requested.unwrap_or(PageRange {
        first_page: 1,
        last_page: page_count,
    });
    if range.first_page == 0 || range.last_page < range.first_page || range.last_page > page_count {
        return Err(DeskError::Invalid(
            "Page range is outside the document.".to_string(),
        ));
    }
    Ok(range)
}

fn add_font(document: &mut Document) -> ObjectId {
    document.add_object(lopdf::dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica"
    })
}

fn add_stamp_stream(document: &mut Document, label: &str) -> ObjectId {
    let bytes = format!("BT /APBates 10 Tf 460 18 Td ({label}) Tj ET\n").into_bytes();
    document.add_object(lopdf::Stream::new(Dictionary::new(), bytes))
}

fn ensure_font(
    document: &mut Document,
    page_id: ObjectId,
    font_id: ObjectId,
) -> Result<(), DeskError> {
    enum ResourcePlace {
        Inline,
        Reference(ObjectId),
        Missing,
    }

    let place = {
        let page = document
            .get_object(page_id)
            .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
        let dict = page
            .as_dict()
            .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
        match dict.get(b"Resources") {
            Ok(Object::Reference(id)) => ResourcePlace::Reference(*id),
            Ok(Object::Dictionary(_)) => ResourcePlace::Inline,
            Err(_) => ResourcePlace::Missing,
            Ok(_) => {
                return Err(DeskError::Pdf(
                    "Page resources are not a dictionary.".to_string(),
                ));
            }
        }
    };

    let font_dict_id = match place {
        ResourcePlace::Reference(id) => {
            let resource = document
                .get_object_mut(id)
                .map_err(|_| DeskError::Pdf("Resource object is missing.".to_string()))?;
            let dict = resource
                .as_dict_mut()
                .map_err(|_| DeskError::Pdf("Resource object is not a dictionary.".to_string()))?;
            note_font_target(dict, font_id)?
        }
        ResourcePlace::Inline => {
            let page = document
                .get_object_mut(page_id)
                .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
            let dict = page
                .as_dict_mut()
                .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
            match dict.get_mut(b"Resources") {
                Ok(Object::Dictionary(resources)) => note_font_target(resources, font_id)?,
                _ => {
                    return Err(DeskError::Pdf(
                        "Page resources are not a dictionary.".to_string(),
                    ));
                }
            }
        }
        ResourcePlace::Missing => {
            if let Some(mut resources) = inherited_resources(document, page_id) {
                let font_dict_id = note_font_target(&mut resources, font_id)?;
                let page = document
                    .get_object_mut(page_id)
                    .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
                let dict = page
                    .as_dict_mut()
                    .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
                dict.set("Resources", Object::Dictionary(resources));
                font_dict_id
            } else {
                let page = document
                    .get_object_mut(page_id)
                    .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
                let dict = page
                    .as_dict_mut()
                    .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
                let mut fonts = Dictionary::new();
                fonts.set("APBates", Object::Reference(font_id));
                let mut resources = Dictionary::new();
                resources.set("Font", Object::Dictionary(fonts));
                dict.set("Resources", Object::Dictionary(resources));
                None
            }
        }
    };

    if let Some(font_dict_id) = font_dict_id {
        let object = document
            .get_object_mut(font_dict_id)
            .map_err(|_| DeskError::Pdf("Font dictionary is missing.".to_string()))?;
        let fonts = object
            .as_dict_mut()
            .map_err(|_| DeskError::Pdf("Font resource is not a dictionary.".to_string()))?;
        fonts.set("APBates", Object::Reference(font_id));
    }
    Ok(())
}

fn note_font_target(
    resources: &mut Dictionary,
    font_id: ObjectId,
) -> Result<Option<ObjectId>, DeskError> {
    match resources.get(b"Font") {
        Ok(Object::Reference(id)) => Ok(Some(*id)),
        Ok(Object::Dictionary(_)) => {
            if let Ok(Object::Dictionary(fonts)) = resources.get_mut(b"Font") {
                fonts.set("APBates", Object::Reference(font_id));
                Ok(None)
            } else {
                Err(DeskError::Pdf(
                    "Font resource is not a dictionary.".to_string(),
                ))
            }
        }
        Err(_) => {
            let mut fonts = Dictionary::new();
            fonts.set("APBates", Object::Reference(font_id));
            resources.set("Font", Object::Dictionary(fonts));
            Ok(None)
        }
        Ok(_) => Err(DeskError::Pdf(
            "Font resource is not a dictionary.".to_string(),
        )),
    }
}

fn inherited_resources(document: &Document, page_id: ObjectId) -> Option<Dictionary> {
    let page = document.get_object(page_id).ok()?.as_dict().ok()?;
    if page.get(b"Resources").is_ok() {
        return None;
    }
    pdf_engine::page_resource_dict(document, page_id)
}

fn append_stamp_stream(
    document: &mut Document,
    page_id: ObjectId,
    stream_id: ObjectId,
) -> Result<(), DeskError> {
    let page = document
        .get_object_mut(page_id)
        .map_err(|_| DeskError::Pdf("Page object is missing.".to_string()))?;
    let dict = page
        .as_dict_mut()
        .map_err(|_| DeskError::Pdf("Page object is not a dictionary.".to_string()))?;
    match dict.get(b"Contents").ok().cloned() {
        Some(Object::Array(mut items)) => {
            items.push(Object::Reference(stream_id));
            dict.set("Contents", Object::Array(items));
        }
        Some(Object::Reference(id)) => {
            dict.set(
                "Contents",
                Object::Array(vec![Object::Reference(id), Object::Reference(stream_id)]),
            );
        }
        None => {
            dict.set("Contents", Object::Reference(stream_id));
        }
        Some(_) => {
            return Err(DeskError::Pdf(
                "Page contents are not a reference or an array.".to_string(),
            ));
        }
    }
    Ok(())
}

fn row_matches(config: &BatesConfig, row: &ProductionIndexRow) -> bool {
    if row.page_first == 0 || row.page_last < row.page_first {
        return false;
    }
    if row.page_count != row.page_last - row.page_first + 1 {
        return false;
    }
    if row.output_name != output_file_name(&row.output_path) {
        return false;
    }
    if super::require_sha256(&row.input_sha256).is_err()
        || super::require_sha256(&row.output_sha256).is_err()
    {
        return false;
    }
    let Some(start) = label_number(config, &row.bates_start) else {
        return false;
    };
    let Some(end) = label_number(config, &row.bates_end) else {
        return false;
    };
    end.checked_sub(start) == Some(row.page_count - 1)
}

fn label_number(config: &BatesConfig, label: &str) -> Option<u32> {
    let rest = label
        .strip_prefix(&config.prefix)?
        .strip_suffix(&config.suffix)?;
    if rest.len() < config.padding as usize || !rest.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let number = rest.parse::<u32>().ok()?;
    if format_bates(&config.prefix, number, config.padding, &config.suffix) == label {
        Some(number)
    } else {
        None
    }
}

fn manifest_digest(config: &BatesConfig, rows: &[ProductionIndexRow]) -> Result<String, DeskError> {
    super::checked_sha256(&canonical_manifest_bytes(config, rows))
}

fn validate_config(config: &BatesConfig) -> Result<(), DeskError> {
    if !label_part_ok(&config.prefix, 1, 20) {
        return Err(DeskError::Invalid(
            "Bates prefix must be 1 to 20 letters, digits, or hyphens.".to_string(),
        ));
    }
    if !config.suffix.is_empty() && !label_part_ok(&config.suffix, 1, 20) {
        return Err(DeskError::Invalid(
            "Bates suffix must be empty or 1 to 20 letters, digits, or hyphens.".to_string(),
        ));
    }
    if config.start_number == 0 {
        return Err(DeskError::Invalid(
            "Bates start number must be at least 1.".to_string(),
        ));
    }
    if !(1..=10).contains(&config.padding) {
        return Err(DeskError::Invalid(
            "Bates padding must be from 1 to 10.".to_string(),
        ));
    }
    Ok(())
}

fn label_part_ok(value: &str, min_len: usize, max_len: usize) -> bool {
    let length = value.chars().count();
    (min_len..=max_len).contains(&length)
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
}

fn validate_source_name(source_name: &str) -> Result<(), DeskError> {
    if field_text_ok(source_name) {
        Ok(())
    } else {
        Err(DeskError::Invalid("Source name is required.".to_string()))
    }
}

fn validate_output_path(path: &str) -> Result<(), DeskError> {
    let lower = path.to_ascii_lowercase();
    if !field_text_ok(path) || path.contains("://") || !lower.ends_with(".pdf") {
        return Err(DeskError::Invalid(
            "Output path must be a local PDF path.".to_string(),
        ));
    }
    Ok(())
}

fn field_text_ok(value: &str) -> bool {
    let length = value.chars().count();
    (1..=260).contains(&length)
        && !value.chars().any(|ch| ch.is_control() || ch == '\t')
        && !value.split(['\\', '/']).any(|segment| segment == "..")
}

fn output_file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn sha256_hex(bytes: &[u8]) -> String {
    crate::pdf_engine::sha256_hex(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::licensing::{EVAL_KEY_EXPIRED, EVAL_KEY_UNEXPIRED};
    use crate::production_desk::{ActorRole, ProcessingMode};

    fn bates_config(prefix: &str, start: u32, padding: u8, suffix: &str) -> BatesConfig {
        BatesConfig {
            prefix: prefix.to_string(),
            start_number: start,
            padding,
            suffix: suffix.to_string(),
        }
    }

    fn sample_pdf(page_count: u32) -> Vec<u8> {
        let mut document = Document::with_version("1.4");
        let pages_id = document.new_object_id();
        let mut kids = Vec::new();
        for index in 1..=page_count {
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
            let text = format!("BT /F1 12 Tf 72 720 Td (P{index}) Tj ET");
            document.set_object(
                content_id,
                lopdf::Stream::new(lopdf::dictionary!(), text.into_bytes()),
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
            kids.push(Object::Reference(page_id));
        }

        let mut pages = Dictionary::new();
        pages.set("Type", "Pages");
        pages.set("Kids", Object::Array(kids));
        pages.set("Count", i64::from(page_count));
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
    fn numbers_a_row_after_the_key_check() {
        let config = bates_config("ACME", 12, 6, "");
        let job = authorize_bates(config.clone(), EVAL_KEY_UNEXPIRED).expect("job");
        assert_eq!(job.seat, "ALPHA-01");
        let range = PageRange::new(1, 3).unwrap();
        let sha_in = "ab".repeat(32);
        let sha_out = "cd".repeat(32);
        let row = index_row(
            &job.config,
            "letter.pdf",
            range,
            "stamped_letter.pdf",
            &sha_in,
            &sha_out,
        )
        .expect("row");
        assert_eq!(row.bates_start, "ACME000012");
        assert_eq!(row.bates_end, "ACME000014");
        assert_eq!(row.page_count, 3);
        assert_eq!(row.output_name, "stamped_letter.pdf");
        let manifest = manifest_for(&job, vec![row]).expect("manifest");
        verify_manifest(&manifest).expect("verify");
        let encoded = serde_json::to_string(&manifest).unwrap();
        let decoded: ProductionManifest = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, manifest);
    }

    #[test]
    fn rejects_bad_keys_and_bad_prefix() {
        let config = bates_config("ACME", 1, 4, "");
        assert_eq!(
            authorize_bates(config, EVAL_KEY_EXPIRED)
                .unwrap_err()
                .to_string(),
            "License key expired."
        );
        let spaced = bates_config("AC ME", 1, 4, "");
        assert_eq!(
            authorize_bates(spaced, EVAL_KEY_UNEXPIRED)
                .unwrap_err()
                .to_string(),
            "Bates prefix must be 1 to 20 letters, digits, or hyphens."
        );
        let bad_suffix = bates_config("ACME", 1, 4, " ");
        assert_eq!(
            authorize_bates(bad_suffix, EVAL_KEY_UNEXPIRED)
                .unwrap_err()
                .to_string(),
            "Bates suffix must be empty or 1 to 20 letters, digits, or hyphens."
        );
    }

    #[test]
    fn stamp_is_stable_and_honors_range_and_suffix() {
        let input = sample_pdf(2);
        let full = stamp_pdf_bytes(
            &input,
            EVAL_KEY_UNEXPIRED,
            bates_config("EX", 1, 6, "-R"),
            "motion.pdf",
            "out/motion.pdf",
            None,
        )
        .expect("stamp");
        let again = stamp_pdf_bytes(
            &input,
            EVAL_KEY_UNEXPIRED,
            bates_config("EX", 1, 6, "-R"),
            "motion.pdf",
            "out/motion.pdf",
            None,
        )
        .expect("repeat");
        assert_eq!(full.bytes, again.bytes);
        assert_eq!(full.row.input_sha256, sha256_hex(&input));
        assert_eq!(full.row.output_sha256, sha256_hex(&full.bytes));
        assert_eq!(full.row.bates_start, "EX000001-R");
        assert_eq!(full.row.bates_end, "EX000002-R");
        assert_eq!(full.row.page_first, 1);
        assert_eq!(full.row.page_last, 2);
        assert_eq!(full.row.output_name, "motion.pdf");
        assert!(contains_bytes(&full.bytes, b"EX000001-R"));
        assert!(contains_bytes(&full.bytes, b"EX000002-R"));
        assert!(contains_bytes(&full.bytes, b"P1"));
        assert!(contains_bytes(&full.bytes, b"P2"));
        confirm_index_digests(&full.row, &input, &input, &full.bytes, &full.bytes)
            .expect("digests");
        let short = &input[..input.len() - 1];
        let mismatch =
            confirm_index_digests(&full.row, &input, short, &full.bytes, &full.bytes).unwrap_err();
        assert_eq!(
            mismatch.to_string(),
            format!(
                "Hashed byte count {}. Read-back byte count {}.",
                input.len(),
                short.len()
            )
        );
        let drifted = {
            let mut row = full.row.clone();
            row.output_sha256 = "ab".repeat(32);
            row
        };
        let digest_mismatch =
            confirm_index_digests(&drifted, &input, &input, &full.bytes, &full.bytes).unwrap_err();
        assert_eq!(
            digest_mismatch.to_string(),
            "Production index digest does not match the files."
        );
        let mut same_length = full.bytes.clone();
        same_length[0] ^= 0x01;
        let read_back = confirm_index_digests(&full.row, &input, &input, &full.bytes, &same_length)
            .unwrap_err();
        assert_eq!(
            read_back.to_string(),
            "Read-back bytes do not match the hashed bytes."
        );

        let second_page = stamp_pdf_bytes(
            &input,
            EVAL_KEY_UNEXPIRED,
            bates_config("EX", 5, 6, ""),
            "motion.pdf",
            "out/page2.pdf",
            Some(PageRange::new(2, 2).unwrap()),
        )
        .expect("range");
        assert_eq!(second_page.row.page_count, 1);
        assert_eq!(second_page.row.bates_start, "EX000005");
        assert_eq!(second_page.row.bates_end, "EX000005");
        assert!(contains_bytes(&second_page.bytes, b"EX000005"));
        assert!(!contains_bytes(&second_page.bytes, b"EX000006"));

        let err = stamp_pdf_bytes(
            b"not a pdf",
            EVAL_KEY_EXPIRED,
            bates_config("EX", 1, 4, ""),
            "motion.pdf",
            "out/motion.pdf",
            None,
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "License key expired.");

        let audit = audit_for_stamp(
            &full.row,
            "ada-01",
            ActorRole::Producer,
            "ACME-100",
            ProcessingMode::StrictLocalZeroEgress,
        )
        .expect("audit");
        assert_eq!(audit.input_sha256, full.row.input_sha256);
        assert_eq!(audit.output_sha256, full.row.output_sha256);
        assert_eq!(audit.mode, ProcessingMode::StrictLocalZeroEgress);
    }

    #[test]
    fn production_index_order_does_not_follow_input_order() {
        let alpha = sample_pdf(1);
        let beta = sample_pdf(1);
        let set = stamp_set(
            &[
                StampSource {
                    source_name: "b.pdf",
                    output_path: "out/b.pdf",
                    bytes: &beta,
                    page_range: None,
                },
                StampSource {
                    source_name: "a.pdf",
                    output_path: "out/a.pdf",
                    bytes: &alpha,
                    page_range: None,
                },
            ],
            EVAL_KEY_UNEXPIRED,
            bates_config("ACME", 10, 4, ""),
        )
        .expect("set");
        assert_eq!(set.manifest.rows.len(), 2);
        assert_eq!(set.manifest.rows[0].source_name, "a.pdf");
        assert_eq!(set.manifest.rows[0].bates_start, "ACME0010");
        assert_eq!(set.manifest.rows[1].source_name, "b.pdf");
        assert_eq!(set.manifest.rows[1].bates_start, "ACME0011");
        assert_eq!(set.files[0].row, set.manifest.rows[0]);
        verify_manifest(&set.manifest).expect("verify");

        let mut flipped = set.manifest.rows.clone();
        flipped.reverse();
        let job = authorize_bates(bates_config("ACME", 10, 4, ""), EVAL_KEY_UNEXPIRED).unwrap();
        let repaired = manifest_for(&job, flipped).expect("repair");
        assert_eq!(repaired.rows[0].source_name, "a.pdf");
        assert_eq!(repaired.manifest_sha256, set.manifest.manifest_sha256);

        let repeated = stamp_set(
            &[
                StampSource {
                    source_name: "a.pdf",
                    output_path: "out/a.pdf",
                    bytes: &alpha,
                    page_range: None,
                },
                StampSource {
                    source_name: "b.pdf",
                    output_path: "out/b.pdf",
                    bytes: &beta,
                    page_range: None,
                },
            ],
            EVAL_KEY_UNEXPIRED,
            bates_config("ACME", 10, 4, ""),
        )
        .expect("repeat");
        assert_eq!(repeated.manifest, set.manifest);
        assert_eq!(repeated.files[0].bytes, set.files[0].bytes);
        assert_eq!(repeated.files[1].bytes, set.files[1].bytes);
    }

    #[test]
    fn stamp_keeps_inherited_page_resources() {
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
            b"BT /F1 12 Tf 72 720 Td (Hello) Tj ET".to_vec(),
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
        document.save_to(&mut input).expect("inherited pdf");

        let stamped = stamp_pdf_bytes(
            &input,
            EVAL_KEY_UNEXPIRED,
            bates_config("EX", 1, 4, ""),
            "motion.pdf",
            "out/motion.pdf",
            None,
        )
        .expect("stamp");
        assert!(contains_bytes(&stamped.bytes, b"Hello"));
        assert!(contains_bytes(&stamped.bytes, b"EX0001"));
        let loaded = Document::load_mem(&stamped.bytes).expect("reload");
        let stamped_page = *loaded.get_pages().get(&1).unwrap();
        let page = loaded.get_object(stamped_page).unwrap().as_dict().unwrap();
        let resources = page.get(b"Resources").unwrap().as_dict().unwrap();
        let fonts = resources.get(b"Font").unwrap().as_dict().unwrap();
        assert!(fonts.get(b"F1").is_ok());
        assert!(fonts.get(b"APBates").is_ok());
    }

    fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack
                .windows(needle.len())
                .any(|window| window == needle)
    }
}
