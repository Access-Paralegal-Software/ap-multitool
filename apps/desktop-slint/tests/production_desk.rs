//! Integration coverage for the Wave 1 production desk.
//!
//! Author: Alan Woodyard.

use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use ap_desktop_slint::licensing::{self, LicenseManager};
use ap_desktop_slint::pdf_engine;
use ap_desktop_slint::production_desk::bates_stamp::{
    audit_for_stamp, authorize_bates, confirm_index_digests, stamp_pdf_bytes, stamp_set,
    verify_manifest, write_stamped_file, BatesConfig, PageRange, ProductionManifest, StampSource,
};
use ap_desktop_slint::production_desk::metadata_scrubber::{
    audit_for_scrub, scrub_pdf_bytes, ScrubReport,
};
use ap_desktop_slint::production_desk::preflight_ocr::{
    apply_local_ocr, audit_for_ocr, audit_for_preflight, authorize_preflight,
    detect_frcp_review_leads, inspect_pdf, AppleVisionOcrEngine, FrcpCategory, OcrBackend,
    OcrBoundingBox, OcrEngine, OcrRuntimeOptions, OcrSpan, OcrsRtenEngine, PageText,
    PdfiumRasterizer, PreflightRequest, Tier3CliOcrEngine, WindowsMediaOcrEngine,
    FRCP_NON_CERTIFICATION_WARNING,
};
use ap_desktop_slint::production_desk::redaction_cert::{
    audit_for_redaction, authorize_redaction, certificate_pdf, redact_pdf_bytes, text_inside_boxes,
    verify_certificate_pdf, RedactionBox, RedactionSpec,
};
use ap_desktop_slint::production_desk::{
    commit_local_bytes, companion_sync_ref, record_mode, run_offline, ActorRole, CollaborationKind,
    ProcessingMode,
};
use lopdf::{Dictionary, Document, Object};
use sha2::{Digest, Sha256};

const EVAL_KEY_UNEXPIRED: &str = "PMRGK-6DQEI-5CEMR-QGI3S-2MJRF-UYDCI-RMEJU-WC5BC-HIRDE-MBSGY-WTCMJ-NGAYS-ELBCO-NSWC5-BCHIR-ECTCQ-JBAS2-MBREI-WCE5D-ZOBSS-EORCO-RZGSY-LMEIW-CE5RC-HIYX2-LUJ2E-PZ5O3-VFVKT-GKYXW-4D322-52S7T-QC3VD-KSEDV-PNNFQ-KPBPC-WCFN2-OA5AL-ZDGY2-YAW7J-PZ2AY-F2JFY-JSPXU-DIISX-YDWZX-PC2UW-ZBQY";
const EVAL_KEY_EXPIRED: &str = "PMRGK-6DQEI-5CEMR-QGIYC-2MBRF-UYDCI-RMEJU-WC5BC-HIRDE-MBRHE-WTCMR-NGAYS-ELBCO-NSWC5-BCHIR-ECTCQ-JBAS2-MBREI-WCE5D-ZOBSS-EORCO-RZGSY-LMEIW-CE5RC-HIYX2-LX37K-HDZOM-3OY7Y-K2GAA-BJPHR-CG2BX-D7DGY-A5X43-DT6EY-JJZA5-OJG3F-GOCCJ-EO5BR-NY4SI-LCYDF-CVJ6H-E2QWE-KEYN2-L5XYI-DI4YJ-3EAY";

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn sample_pdf() -> Vec<u8> {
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

    let xmp = b"<?xpacket begin=\"\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\">Jane Doe</x:xmpmeta><?xpacket end=\"w\"?>";
    let meta_id = document.add_object(lopdf::Stream::new(
        lopdf::dictionary! {
            "Type" => "Metadata",
            "Subtype" => "XML"
        },
        xmp.to_vec(),
    ));
    let mut catalog = Dictionary::new();
    catalog.set("Type", "Catalog");
    catalog.set("Pages", Object::Reference(pages_id));
    catalog.set("Metadata", Object::Reference(meta_id));
    let catalog_id = document.add_object(catalog);
    document.trailer.set("Root", Object::Reference(catalog_id));

    let mut info = Dictionary::new();
    info.set("Author", Object::string_literal("Jane Doe"));
    info.set("Title", Object::string_literal("Secret Title"));
    info.set("CreationDate", Object::string_literal("D:20200101120000Z"));
    info.set("ModDate", Object::string_literal("D:20240615101112Z"));
    let info_id = document.add_object(info);
    document.trailer.set("Info", Object::Reference(info_id));
    document.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;

    let mut bytes = Vec::new();
    document.save_to(&mut bytes).expect("sample pdf");
    bytes
}

#[test]
fn scrubber_digests_and_second_pass_stay_stable() {
    let input = sample_pdf();
    let once = scrub_pdf_bytes(&input, EVAL_KEY_UNEXPIRED).expect("scrub");
    assert_eq!(once.report.input_sha256, sha256_hex(&input));
    assert_eq!(once.report.output_sha256, sha256_hex(&once.bytes));
    assert_ne!(once.report.input_sha256, once.report.output_sha256);
    assert!(once
        .report
        .stripped_fields
        .iter()
        .any(|field| field == "Info:Author"));
    assert!(once
        .report
        .stripped_fields
        .iter()
        .any(|field| field == "XMP"));
    assert!(once.bytes.windows(5).any(|window| window == b"Hello"));
    assert!(!once.bytes.windows(8).any(|window| window == b"Jane Doe"));

    let second = scrub_pdf_bytes(&once.bytes, EVAL_KEY_UNEXPIRED).expect("second");
    assert!(second.report.stripped_fields.is_empty());
    assert_eq!(second.bytes, once.bytes);
    assert_eq!(second.report.output_sha256, once.report.output_sha256);

    let expired = scrub_pdf_bytes(&input, EVAL_KEY_EXPIRED).unwrap_err();
    assert_eq!(expired.to_string(), "License key expired.");
}

#[test]
fn offline_cli_writes_pdf_and_report() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ap-production-desk-{stamp}"));
    fs::create_dir_all(&dir).unwrap();
    let input_path = dir.join("in.pdf");
    let output_path = dir.join("out.pdf");
    let report_path = dir.join("report.json");
    fs::write(&input_path, sample_pdf()).unwrap();

    run_offline(&[
        "scrub".to_string(),
        "--key".to_string(),
        EVAL_KEY_UNEXPIRED.to_string(),
        "--input".to_string(),
        input_path.display().to_string(),
        "--output".to_string(),
        output_path.display().to_string(),
        "--report".to_string(),
        report_path.display().to_string(),
    ])
    .expect("cli");

    let output = fs::read(&output_path).unwrap();
    let report: ScrubReport =
        serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(report.output_sha256, sha256_hex(&output));
    assert!(report
        .stripped_fields
        .iter()
        .any(|field| field == "Info:Title"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn wave1_module_boundaries_reject_expired_keys() {
    let bates = authorize_bates(
        BatesConfig {
            prefix: "EX".to_string(),
            start_number: 1,
            padding: 4,
            suffix: String::new(),
        },
        EVAL_KEY_EXPIRED,
    )
    .unwrap_err();
    assert_eq!(bates.to_string(), "License key expired.");

    let preflight = authorize_preflight(
        PreflightRequest {
            document_label: "brief.pdf".to_string(),
        },
        EVAL_KEY_EXPIRED,
    )
    .unwrap_err();
    assert_eq!(preflight.to_string(), "License key expired.");

    let redaction = authorize_redaction(
        RedactionSpec {
            boxes: vec![RedactionBox {
                page: 1,
                x: 1.0,
                y: 1.0,
                width: 2.0,
                height: 2.0,
            }],
            reason: "Name".to_string(),
        },
        EVAL_KEY_EXPIRED,
    )
    .unwrap_err();
    assert_eq!(redaction.to_string(), "License key expired.");

    let stamped = stamp_pdf_bytes(
        b"not a pdf",
        EVAL_KEY_EXPIRED,
        BatesConfig {
            prefix: "EX".to_string(),
            start_number: 1,
            padding: 4,
            suffix: String::new(),
        },
        "brief.pdf",
        "out/brief.pdf",
        None,
    )
    .unwrap_err();
    assert_eq!(stamped.to_string(), "License key expired.");
}

fn bates_config(prefix: &str, start: u32, padding: u8, suffix: &str) -> BatesConfig {
    BatesConfig {
        prefix: prefix.to_string(),
        start_number: start,
        padding,
        suffix: suffix.to_string(),
    }
}

fn sample_pdf_pages(page_count: u32) -> Vec<u8> {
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
fn bates_stamp_and_index_are_stable_offline() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ap-bates-index-{stamp}"));
    fs::create_dir_all(&dir).unwrap();
    let alpha_path = dir.join("a.pdf");
    let beta_path = dir.join("b.pdf");
    let alpha = sample_pdf_pages(2);
    let beta = sample_pdf_pages(1);

    let expired = stamp_set(
        &[StampSource {
            source_name: "a.pdf",
            output_path: alpha_path.to_str().unwrap(),
            bytes: &alpha,
            page_range: None,
        }],
        EVAL_KEY_EXPIRED,
        bates_config("ACME", 1, 6, ""),
    )
    .unwrap_err();
    assert_eq!(expired.to_string(), "License key expired.");
    assert!(!alpha_path.exists());

    let set = stamp_set(
        &[
            StampSource {
                source_name: "b.pdf",
                output_path: beta_path.to_str().unwrap(),
                bytes: &beta,
                page_range: None,
            },
            StampSource {
                source_name: "a.pdf",
                output_path: alpha_path.to_str().unwrap(),
                bytes: &alpha,
                page_range: Some(PageRange::new(1, 2).unwrap()),
            },
        ],
        EVAL_KEY_UNEXPIRED,
        bates_config("ACME", 7, 6, "-EX"),
    )
    .expect("set");

    assert_eq!(set.manifest.prefix, "ACME");
    assert_eq!(set.manifest.suffix, "-EX");
    assert_eq!(set.manifest.start_number, 7);
    assert_eq!(set.manifest.padding, 6);
    assert_eq!(set.manifest.rows[0].source_name, "a.pdf");
    assert_eq!(set.manifest.rows[0].bates_start, "ACME000007-EX");
    assert_eq!(set.manifest.rows[0].bates_end, "ACME000008-EX");
    assert_eq!(set.manifest.rows[0].page_first, 1);
    assert_eq!(set.manifest.rows[0].page_last, 2);
    assert_eq!(set.manifest.rows[0].input_sha256, sha256_hex(&alpha));
    assert_eq!(
        set.manifest.rows[0].output_sha256,
        sha256_hex(&set.files[0].bytes)
    );
    assert_eq!(set.manifest.rows[1].source_name, "b.pdf");
    assert_eq!(set.manifest.rows[1].bates_start, "ACME000009-EX");
    assert_eq!(set.manifest.rows[1].bates_end, "ACME000009-EX");
    verify_manifest(&set.manifest).expect("manifest");
    confirm_index_digests(
        &set.files[0].row,
        &alpha,
        &alpha,
        &set.files[0].bytes,
        &set.files[0].bytes,
    )
    .expect("digests");
    let mismatch_path = dir.join("mismatch.pdf");
    let mismatch_len = set.files[0].bytes.len();
    let mismatch = commit_local_bytes(
        mismatch_path.to_str().unwrap(),
        &set.files[0].bytes,
        &set.files[0].bytes[..mismatch_len - 1],
    )
    .unwrap_err();
    assert_eq!(
        mismatch.to_string(),
        format!(
            "Hashed byte count {mismatch_len}. Read-back byte count {}.",
            mismatch_len - 1
        )
    );
    assert!(!mismatch_path.exists());

    let repeated = stamp_set(
        &[
            StampSource {
                source_name: "a.pdf",
                output_path: alpha_path.to_str().unwrap(),
                bytes: &alpha,
                page_range: Some(PageRange::new(1, 2).unwrap()),
            },
            StampSource {
                source_name: "b.pdf",
                output_path: beta_path.to_str().unwrap(),
                bytes: &beta,
                page_range: None,
            },
        ],
        EVAL_KEY_UNEXPIRED,
        bates_config("ACME", 7, 6, "-EX"),
    )
    .expect("repeat");
    assert_eq!(repeated.manifest, set.manifest);
    assert_eq!(repeated.files[0].bytes, set.files[0].bytes);

    write_stamped_file(alpha_path.to_str().unwrap(), &set.files[0].bytes).expect("write");
    let written = fs::read(&alpha_path).unwrap();
    assert_eq!(sha256_hex(&written), set.manifest.rows[0].output_sha256);
    assert!(contains_bytes(&written, b"ACME000007-EX"));
    assert!(contains_bytes(&written, b"ACME000008-EX"));

    let strict = audit_for_stamp(
        &set.manifest.rows[0],
        "ada-01",
        ActorRole::Producer,
        "ACME-100",
        ProcessingMode::StrictLocalZeroEgress,
    )
    .expect("stamp audit");
    assert_eq!(strict.input_sha256, set.manifest.rows[0].input_sha256);
    assert_eq!(strict.output_sha256, set.manifest.rows[0].output_sha256);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stamp_command_writes_a_manifest_after_read_back() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ap-bates-cli-{stamp}"));
    fs::create_dir_all(&dir).unwrap();
    let input_path = dir.join("motion.pdf");
    let output_path = dir.join("stamped.pdf");
    let manifest_path = dir.join("index.json");
    let input = sample_pdf_pages(2);
    fs::write(&input_path, &input).unwrap();

    let expired = run_offline(&[
        "stamp".to_string(),
        "--key".to_string(),
        EVAL_KEY_EXPIRED.to_string(),
        "--input".to_string(),
        input_path.display().to_string(),
        "--output".to_string(),
        output_path.display().to_string(),
        "--prefix".to_string(),
        "EX".to_string(),
        "--start".to_string(),
        "5".to_string(),
        "--padding".to_string(),
        "6".to_string(),
        "--suffix".to_string(),
        "-R".to_string(),
        "--pages".to_string(),
        "2-2".to_string(),
        "--manifest".to_string(),
        manifest_path.display().to_string(),
    ])
    .unwrap_err();
    assert_eq!(expired.to_string(), "License key expired.");
    assert!(!output_path.exists());
    assert!(!manifest_path.exists());

    run_offline(&[
        "stamp".to_string(),
        "--key".to_string(),
        EVAL_KEY_UNEXPIRED.to_string(),
        "--input".to_string(),
        input_path.display().to_string(),
        "--output".to_string(),
        output_path.display().to_string(),
        "--prefix".to_string(),
        "EX".to_string(),
        "--start".to_string(),
        "5".to_string(),
        "--padding".to_string(),
        "6".to_string(),
        "--suffix".to_string(),
        "-R".to_string(),
        "--pages".to_string(),
        "2-2".to_string(),
        "--source".to_string(),
        "motion.pdf".to_string(),
        "--manifest".to_string(),
        manifest_path.display().to_string(),
    ])
    .expect("stamp cli");

    let written = fs::read(&output_path).unwrap();
    let manifest: ProductionManifest =
        serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    verify_manifest(&manifest).expect("manifest");
    assert_eq!(manifest.rows.len(), 1);
    assert_eq!(manifest.rows[0].page_first, 2);
    assert_eq!(manifest.rows[0].page_last, 2);
    assert_eq!(manifest.rows[0].bates_start, "EX000005-R");
    assert_eq!(manifest.rows[0].bates_end, "EX000005-R");
    assert_eq!(manifest.rows[0].input_sha256, sha256_hex(&input));
    assert_eq!(manifest.rows[0].output_sha256, sha256_hex(&written));
    pdf_engine::confirm_read_back_count(
        written.len() as u64,
        fs::read(&output_path).unwrap().len() as u64,
    )
    .expect("read back");
    assert!(contains_bytes(&written, b"EX000005-R"));
    assert!(!contains_bytes(&written, b"EX000006-R"));
    confirm_index_digests(&manifest.rows[0], &input, &input, &written, &written)
        .expect("row digests");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn convenience_and_strict_mode_records_stay_offline() {
    let input = sample_pdf();
    let scrubbed = scrub_pdf_bytes(&input, EVAL_KEY_UNEXPIRED).expect("scrub");
    let strict_audit = audit_for_scrub(
        &scrubbed.report,
        "ada-01",
        ActorRole::Paralegal,
        "ACME-100",
        ProcessingMode::StrictLocalZeroEgress,
    )
    .expect("strict audit");
    let shared_audit = audit_for_scrub(
        &scrubbed.report,
        "ben-02",
        ActorRole::Reviewer,
        "ACME-100",
        ProcessingMode::ConvenienceShared,
    )
    .expect("shared audit");
    assert_eq!(strict_audit.mode, ProcessingMode::StrictLocalZeroEgress);
    assert_eq!(shared_audit.mode, ProcessingMode::ConvenienceShared);
    assert_eq!(strict_audit.input_sha256, scrubbed.report.input_sha256);
    assert_eq!(shared_audit.output_sha256, scrubbed.report.output_sha256);
    assert_ne!(strict_audit, shared_audit);

    let local = companion_sync_ref(
        CollaborationKind::LocalFolder,
        "Chambers folder",
        r"C:\Matters\ACME-100",
        "ACME-100",
        "vol1/letter.pdf",
    )
    .expect("local");
    let strict_mode = record_mode(
        ProcessingMode::StrictLocalZeroEgress,
        "ACME-100",
        Some(local),
    )
    .expect("strict mode");
    assert_eq!(
        strict_mode.sync.as_ref().unwrap().target.locator,
        r"C:\Matters\ACME-100"
    );

    let bucket = companion_sync_ref(
        CollaborationKind::ObjectBucket,
        "Firm bucket",
        "s3://acme-docs/matters/vol1",
        "ACME-100",
        "vol1/letter.pdf",
    )
    .expect("bucket");
    let endpoint = companion_sync_ref(
        CollaborationKind::SelfHostedEndpoint,
        "Chambers desk",
        "https://desk.example:8443/v1",
        "ACME-100",
        "vol1/letter.pdf",
    )
    .expect("endpoint");
    let drive = companion_sync_ref(
        CollaborationKind::FirmDrive,
        "Matter drive",
        r"\\files\Matters\ACME-100",
        "ACME-100",
        "vol1/letter.pdf",
    )
    .expect("drive");
    let convenience = record_mode(
        ProcessingMode::ConvenienceShared,
        "ACME-100",
        Some(bucket.clone()),
    )
    .expect("convenience");
    assert_eq!(convenience.mode, ProcessingMode::ConvenienceShared);
    assert_eq!(
        convenience.sync.unwrap().target.locator,
        bucket.target.locator
    );
    for remote in [bucket, endpoint, drive] {
        let err = record_mode(
            ProcessingMode::StrictLocalZeroEgress,
            "ACME-100",
            Some(remote),
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Strict local mode records a local folder only."
        );
    }

    let bad_key = scrub_pdf_bytes(&input, "not-a-key").unwrap_err();
    assert_eq!(bad_key.to_string(), "License key is not valid.");
}

fn finding_detail<'a>(
    report: &'a ap_desktop_slint::production_desk::preflight_ocr::PreflightReport,
    scope: &str,
    kind: &str,
) -> &'a str {
    report
        .findings
        .iter()
        .find(|item| item.scope == scope && item.kind == kind)
        .map(|item| item.detail.as_str())
        .expect("finding")
}

fn page_content(bytes: &[u8]) -> Vec<u8> {
    let document = Document::load_mem(bytes).expect("pdf");
    let page_id = *document.get_pages().get(&1).expect("page");
    pdf_engine::plain_page_content(&document, page_id).expect("content")
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

fn stream_plain(bytes: &[u8]) -> Vec<u8> {
    let document = Document::load_mem(bytes).expect("pdf");
    let mut out = Vec::new();
    for object in document.objects.values() {
        if let Object::Stream(stream) = object {
            if let Ok(plain) = stream.get_plain_content() {
                out.extend_from_slice(&plain);
                out.push(b'\n');
            }
        }
    }
    out
}

fn image_only_pdf() -> Vec<u8> {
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
    document.save_to(&mut bytes).expect("image pdf");
    bytes
}

fn redaction_fixture_pdf() -> Vec<u8> {
    let mut document = Document::with_version("1.4");
    let pages_id = document.new_object_id();
    let page_id = document.new_object_id();
    let font_id = document.add_object(lopdf::dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica"
    });
    let secret_image = document.add_object(lopdf::Stream::new(
        lopdf::dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 1,
            "Height" => 1,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8
        },
        b"IMGSECRET-MARKER".to_vec(),
    ));
    let keep_image = document.add_object(lopdf::Stream::new(
        lopdf::dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 1,
            "Height" => 1,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8
        },
        b"KEEPIMG-MARKER".to_vec(),
    ));
    let first = document.add_object(lopdf::Stream::new(
        lopdf::dictionary!(),
        b"BT /F1 12 Tf 72 720 Td (Hello) Tj ET\nq 200 0 0 40 100 100 cm /Im1 Do Q\nq 20 0 0 20 400 400 cm /Im2 Do Q".to_vec(),
    ));
    let second = document.add_object(lopdf::Stream::new(
        lopdf::dictionary!(),
        b"BT /F1 12 Tf 72 400 Td (SECRET) Tj ET".to_vec(),
    ));
    let mut fonts = Dictionary::new();
    fonts.set("F1", Object::Reference(font_id));
    let mut xobjects = Dictionary::new();
    xobjects.set("Im1", Object::Reference(secret_image));
    xobjects.set("Im2", Object::Reference(keep_image));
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
    page.set(
        "Contents",
        Object::Array(vec![Object::Reference(first), Object::Reference(second)]),
    );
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
    document.save_to(&mut bytes).expect("redaction fixture");
    bytes
}

fn redaction_spec(boxes: Vec<RedactionBox>) -> RedactionSpec {
    RedactionSpec {
        boxes,
        reason: "Account number".to_string(),
    }
}

fn flip_certificate_signature(cert: &[u8]) -> Vec<u8> {
    let mut document = Document::load_mem(cert).expect("cert");
    let root_id = document
        .trailer
        .get(b"Root")
        .unwrap()
        .as_reference()
        .unwrap();
    let catalog = document
        .get_object_mut(root_id)
        .unwrap()
        .as_dict_mut()
        .unwrap();
    let attest = catalog.get_mut(b"APAttest").unwrap().as_dict_mut().unwrap();
    let Object::String(bytes, _) = attest.get_mut(b"SignatureHex").unwrap() else {
        panic!("signature");
    };
    bytes[0] = if bytes[0] == b'a' { b'b' } else { b'a' };
    pdf_engine::recompute_max_id(&mut document);
    let mut out = Vec::new();
    document.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    document.save_to(&mut out).expect("tampered cert");
    out
}

#[test]
fn court_preflight_and_local_ocr_are_stable_offline() {
    let text_pdf = sample_pdf();
    let expired = inspect_pdf(&text_pdf, "motion.pdf", EVAL_KEY_EXPIRED).unwrap_err();
    assert_eq!(expired.to_string(), "License key expired.");
    let bad = inspect_pdf(b"not a pdf", "motion.pdf", EVAL_KEY_EXPIRED).unwrap_err();
    assert_eq!(bad.to_string(), "License key expired.");

    let report = inspect_pdf(&text_pdf, " motion.pdf ", EVAL_KEY_UNEXPIRED).expect("inspect");
    let again = inspect_pdf(&text_pdf, "motion.pdf", EVAL_KEY_UNEXPIRED).expect("inspect again");
    assert_eq!(again, report);
    assert_eq!(report.document_label, "motion.pdf");
    assert_eq!(report.page_count, 1);
    assert!(report.has_text_layer);
    assert!(!report.needs_ocr);
    assert_eq!(report.input_sha256, sha256_hex(&text_pdf));
    assert_eq!(report.notes, vec!["Page 1 text characters: 5.".to_string()]);
    assert_eq!(report.pages[0].text_char_count, 5);
    assert!(report.summary.contains("Text layer: yes"));
    assert!(report.summary.contains("Needs OCR: no"));
    assert_eq!(finding_detail(&report, "document", "encryption"), "none");
    assert_eq!(
        finding_detail(&report, "document", "structure"),
        "Catalog and page tree agree. Pages: 1."
    );
    assert_eq!(
        finding_detail(&report, "page-1", "page"),
        "612.0000 by 792.0000"
    );
    assert_eq!(
        finding_detail(&report, "page-1", "font"),
        "Helvetica standard"
    );
    assert!(finding_detail(&report, "page-1", "margin").starts_with("left 72.0000 bottom "));
    assert!(report.findings.iter().any(|item| {
        item.scope == "page-1" && item.kind == "margin" && item.detail == "under 72 points"
    }));

    let kept = apply_local_ocr(&text_pdf, EVAL_KEY_UNEXPIRED, &[]).expect("existing text");
    assert_eq!(kept.bytes, text_pdf);
    assert_eq!(kept.result.output_sha256, kept.result.input_sha256);
    assert_eq!(kept.result.pages_recognized, 1);
    assert_eq!(kept.result.text_char_count, 5);
    assert_eq!(kept.result.extracted_text, "Hello");
    let duplicate = apply_local_ocr(
        &text_pdf,
        EVAL_KEY_UNEXPIRED,
        &[PageText {
            page: 1,
            text: "ACCOUNT 100".to_string(),
        }],
    )
    .unwrap_err();
    assert_eq!(
        duplicate.to_string(),
        "Page 1 already has extractable text."
    );

    let image_pdf = image_only_pdf();
    let image_report = inspect_pdf(&image_pdf, "scan.pdf", EVAL_KEY_UNEXPIRED).expect("image");
    assert!(!image_report.has_text_layer);
    assert!(image_report.needs_ocr);
    assert_eq!(
        image_report.notes,
        vec!["Page 1 needs OCR. Images: 1.".to_string()]
    );
    assert_eq!(finding_detail(&image_report, "page-1", "font"), "none");
    assert_eq!(
        finding_detail(&image_report, "page-1", "margin"),
        "left 72.0000 bottom 700.0000 right 440.0000 top -8.0000"
    );
    let missing = apply_local_ocr(&image_pdf, EVAL_KEY_UNEXPIRED, &[]).unwrap_err();
    assert_eq!(missing.to_string(), "Page 1 needs local OCR text.");

    let ocr = apply_local_ocr(
        &image_pdf,
        EVAL_KEY_UNEXPIRED,
        &[PageText {
            page: 1,
            text: "ACCOUNT 100".to_string(),
        }],
    )
    .expect("ocr");
    let ocr_again = apply_local_ocr(
        &image_pdf,
        EVAL_KEY_UNEXPIRED,
        &[PageText {
            page: 1,
            text: "ACCOUNT 100".to_string(),
        }],
    )
    .expect("ocr again");
    assert_eq!(ocr_again.bytes, ocr.bytes);
    assert_eq!(ocr_again.result, ocr.result);
    assert_eq!(ocr.result.input_sha256, sha256_hex(&image_pdf));
    assert_eq!(ocr.result.output_sha256, sha256_hex(&ocr.bytes));
    assert_ne!(ocr.result.input_sha256, ocr.result.output_sha256);
    assert_eq!(ocr.result.pages_recognized, 1);
    assert_eq!(ocr.result.text_char_count, 11);
    assert_eq!(ocr.result.extracted_text, "ACCOUNT 100");
    assert_eq!(ocr.result.engine_name, "local");
    assert_eq!(ocr.result.engine_mode, "offline");
    assert_eq!(ocr.result.network_calls, 0);
    assert!(ocr.result.detail.contains("Engine: local"));
    assert!(ocr.result.detail.contains("Mode: offline"));
    assert!(ocr.result.detail.contains("Network calls: 0"));
    assert!(contains_bytes(&stream_plain(&ocr.bytes), b"ACCOUNT 100"));
    let after = inspect_pdf(&ocr.bytes, "scan.pdf", EVAL_KEY_UNEXPIRED).expect("after ocr");
    assert!(after.has_text_layer);
    assert!(!after.needs_ocr);

    let audit = audit_for_ocr(
        &ocr.result,
        "ada-01",
        ActorRole::Producer,
        "ACME-100",
        ProcessingMode::StrictLocalZeroEgress,
    )
    .expect("ocr audit");
    assert_eq!(audit.input_sha256, ocr.result.input_sha256);
    assert_eq!(audit.output_sha256, ocr.result.output_sha256);
    let preflight_audit = audit_for_preflight(
        &report,
        "ada-01",
        ActorRole::Reviewer,
        "ACME-100",
        ProcessingMode::ConvenienceShared,
    )
    .expect("preflight audit");
    assert_eq!(preflight_audit.input_sha256, report.input_sha256);
    assert_eq!(preflight_audit.output_sha256, report.input_sha256);
    assert_eq!(preflight_audit.mode, ProcessingMode::ConvenienceShared);
}

#[test]
fn true_redaction_and_certificate_are_stable_offline() {
    let input = redaction_fixture_pdf();
    let spec = redaction_spec(vec![
        RedactionBox {
            page: 1,
            x: 90.0,
            y: 90.0,
            width: 220.0,
            height: 60.0,
        },
        RedactionBox {
            page: 1,
            x: 60.0,
            y: 710.0,
            width: 120.0,
            height: 30.0,
        },
        RedactionBox {
            page: 1,
            x: 60.0,
            y: 390.0,
            width: 120.0,
            height: 30.0,
        },
    ]);
    let expired = redact_pdf_bytes(&input, EVAL_KEY_EXPIRED, spec.clone()).unwrap_err();
    assert_eq!(expired.to_string(), "License key expired.");
    let bad_key = redact_pdf_bytes(b"not a pdf", EVAL_KEY_EXPIRED, spec.clone()).unwrap_err();
    assert_eq!(bad_key.to_string(), "License key expired.");

    let boxes = spec.boxes.clone();
    let before = page_content(&input);
    let before_hits = text_inside_boxes(&before, &boxes).expect("before hits");
    assert!(before_hits.iter().any(|text| text == "Hello"));
    assert!(before_hits.iter().any(|text| text == "SECRET"));
    let redacted = redact_pdf_bytes(&input, EVAL_KEY_UNEXPIRED, spec.clone()).expect("redact");
    let repeated = redact_pdf_bytes(&input, EVAL_KEY_UNEXPIRED, spec).expect("redact again");
    assert_eq!(repeated.bytes, redacted.bytes);
    assert_eq!(
        repeated.attestation.signature_hex,
        redacted.attestation.signature_hex
    );
    assert_eq!(repeated.attestation.payload, redacted.attestation.payload);
    assert_eq!(
        redacted.attestation.payload.input_sha256,
        sha256_hex(&input)
    );
    assert_eq!(
        redacted.attestation.payload.output_sha256,
        sha256_hex(&redacted.bytes)
    );
    assert_eq!(redacted.attestation.payload.seat, "ALPHA-01");
    assert_eq!(redacted.attestation.payload.redaction_count, 3);
    assert_eq!(redacted.attestation.payload.box_pages, vec![1, 1, 1]);

    let plain = stream_plain(&redacted.bytes);
    let after_hits = text_inside_boxes(&page_content(&redacted.bytes), &boxes).expect("after hits");
    assert!(after_hits.is_empty());
    assert!(!contains_bytes(&plain, b"Hello"));
    assert!(!contains_bytes(&plain, b"SECRET"));
    assert!(!contains_bytes(&plain, b"IMGSECRET-MARKER"));
    assert!(contains_bytes(&plain, b"KEEPIMG-MARKER"));
    assert!(contains_bytes(&plain, b"0 0 0 rg"));

    let certificate = certificate_pdf(&redacted.attestation).expect("certificate");
    let certificate_again = certificate_pdf(&redacted.attestation).expect("certificate again");
    assert_eq!(certificate_again, certificate);
    let verified = verify_certificate_pdf(&certificate, &redacted.bytes).expect("verify");
    assert!(verified.shape_ok);
    assert!(verified.signature_checked);
    assert_eq!(verified.detail, "Signature matches.");
    let mismatch = verify_certificate_pdf(&certificate, b"not the redacted file").expect("hash");
    assert!(!mismatch.shape_ok);
    assert!(mismatch.signature_checked);
    assert_eq!(
        mismatch.detail,
        "Redacted file hash does not match the certificate."
    );
    let tampered = flip_certificate_signature(&certificate);
    let rejected = verify_certificate_pdf(&tampered, &redacted.bytes).expect("tamper");
    assert!(rejected.signature_checked);
    assert_eq!(rejected.detail, "Signature does not match.");

    let outside = redact_pdf_bytes(
        &sample_pdf(),
        EVAL_KEY_UNEXPIRED,
        redaction_spec(vec![RedactionBox {
            page: 1,
            x: 10.0,
            y: 10.0,
            width: 20.0,
            height: 20.0,
        }]),
    )
    .expect("outside box");
    assert!(contains_bytes(&stream_plain(&outside.bytes), b"Hello"));
    let outside_cert = certificate_pdf(&outside.attestation).expect("outside cert");
    let outside_ok = verify_certificate_pdf(&outside_cert, &outside.bytes).expect("outside verify");
    assert_eq!(outside_ok.detail, "Signature matches.");

    let strict = audit_for_redaction(
        &redacted.attestation,
        "ada-01",
        ActorRole::Attorney,
        "ACME-100",
        ProcessingMode::StrictLocalZeroEgress,
    )
    .expect("strict redaction audit");
    let shared = audit_for_redaction(
        &redacted.attestation,
        "ben-02",
        ActorRole::Reviewer,
        "ACME-100",
        ProcessingMode::ConvenienceShared,
    )
    .expect("shared redaction audit");
    assert_eq!(strict.mode, ProcessingMode::StrictLocalZeroEgress);
    assert_eq!(shared.mode, ProcessingMode::ConvenienceShared);
    assert_eq!(
        strict.input_sha256,
        redacted.attestation.payload.input_sha256
    );
    assert_eq!(
        shared.output_sha256,
        redacted.attestation.payload.output_sha256
    );
    assert_ne!(strict, shared);
}

#[test]
fn rotated_text_and_form_xobjects_are_scoped_offline() {
    let input = rotated_form_pdf();
    let spec = redaction_spec(vec![
        RedactionBox {
            page: 1,
            x: 60.0,
            y: 690.0,
            width: 220.0,
            height: 130.0,
        },
        RedactionBox {
            page: 1,
            x: 90.0,
            y: 590.0,
            width: 170.0,
            height: 40.0,
        },
    ]);
    let expired = redact_pdf_bytes(&input, EVAL_KEY_EXPIRED, spec.clone()).unwrap_err();
    assert_eq!(expired.to_string(), "License key expired.");
    let redacted = redact_pdf_bytes(&input, EVAL_KEY_UNEXPIRED, spec.clone()).expect("redact");
    let repeated = redact_pdf_bytes(&input, EVAL_KEY_UNEXPIRED, spec).expect("redact again");
    assert_eq!(repeated.bytes, redacted.bytes);
    assert_eq!(repeated.attestation.signature_hex, redacted.attestation.signature_hex);
    assert_eq!(redacted.attestation.payload.algorithm, "Ed25519");
    assert_eq!(redacted.attestation.payload.seat, "ALPHA-01");
    assert_eq!(redacted.attestation.payload.redaction_count, 2);
    assert_eq!(
        redacted.attestation.payload.input_sha256,
        sha256_hex(&input)
    );
    assert_eq!(
        redacted.attestation.payload.output_sha256,
        sha256_hex(&redacted.bytes)
    );
    let plain = stream_plain(&redacted.bytes);
    for marker in ["TURNSECRET", "SCALED", "FORMSECRET", "FORMHIDDEN"] {
        assert!(!contains_bytes(&plain, marker.as_bytes()), "{marker}");
    }
    for marker in ["TURNKEEP", "PLAINKEEP", "FORMKEEP"] {
        assert!(contains_bytes(&plain, marker.as_bytes()), "{marker}");
    }
    let before = text_inside_boxes(&page_content(&input), &redacted_boxes()).expect("before");
    assert!(before.iter().any(|text| text == "SCALED"));
    assert!(before.iter().any(|text| text == "TURNSECRET"));
    assert!(!before.iter().any(|text| text == "TURNKEEP"));
    assert!(!before.iter().any(|text| text == "PLAINKEEP"));
    let after = text_inside_boxes(&page_content(&redacted.bytes), &redacted_boxes()).expect("after");
    assert!(after.is_empty());
    let certificate = certificate_pdf(&redacted.attestation).expect("certificate");
    let verified = verify_certificate_pdf(&certificate, &redacted.bytes).expect("verify");
    assert_eq!(verified.detail, "Signature matches.");
}

fn redacted_boxes() -> Vec<RedactionBox> {
    vec![
        RedactionBox {
            page: 1,
            x: 60.0,
            y: 690.0,
            width: 220.0,
            height: 130.0,
        },
        RedactionBox {
            page: 1,
            x: 90.0,
            y: 590.0,
            width: 170.0,
            height: 40.0,
        },
    ]
}

fn rotated_form_pdf() -> Vec<u8> {
    let mut document = Document::with_version("1.4");
    let font_id = document.add_object(lopdf::dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica"
    });
    let mut near_fonts = Dictionary::new();
    near_fonts.set("F1", Object::Reference(font_id));
    let mut near_resources = Dictionary::new();
    near_resources.set("Font", Object::Dictionary(near_fonts));
    let mut near_dict = Dictionary::new();
    near_dict.set("Type", "XObject");
    near_dict.set("Subtype", "Form");
    near_dict.set("FormType", 1);
    near_dict.set(
        "BBox",
        Object::Array(vec![0.into(), 0.into(), 200.into(), 40.into()]),
    );
    near_dict.set("Resources", Object::Dictionary(near_resources));
    let near = document.add_object(lopdf::Stream::new(
        near_dict,
        b"BT /F1 12 Tf 8 8 Td (FORMSECRET) Tj ET".to_vec(),
    ));
    let mut far_fonts = Dictionary::new();
    far_fonts.set("F1", Object::Reference(font_id));
    let mut far_resources = Dictionary::new();
    far_resources.set("Font", Object::Dictionary(far_fonts));
    let mut far_dict = Dictionary::new();
    far_dict.set("Type", "XObject");
    far_dict.set("Subtype", "Form");
    far_dict.set("FormType", 1);
    far_dict.set(
        "BBox",
        Object::Array(vec![0.into(), 0.into(), 180.into(), 40.into()]),
    );
    far_dict.set("Resources", Object::Dictionary(far_resources));
    let far = document.add_object(lopdf::Stream::new(
        far_dict,
        b"/Span <</ActualText (FORMHIDDEN)>> BDC\nBT /F1 12 Tf 4 4 Td (FORMKEEP) Tj ET\nEMC".to_vec(),
    ));
    let mut fonts = Dictionary::new();
    fonts.set("F1", Object::Reference(font_id));
    let mut xobjects = Dictionary::new();
    xobjects.set("Near", Object::Reference(near));
    xobjects.set("Far", Object::Reference(far));
    let mut resources = Dictionary::new();
    resources.set("Font", Object::Dictionary(fonts));
    resources.set("XObject", Object::Dictionary(xobjects));
    let content = b"q 1 0 0 1 100 600 cm 2 0 0 2 0 0 cm BT /F1 12 Tf 0 0 Td (SCALED) Tj ET Q\nBT /F1 12 Tf 0 1 -1 0 400 120 Tm (TURNKEEP) Tj ET\nBT /F1 12 Tf 0 1 -1 0 100 720 Tm (TURNSECRET) Tj ET\nBT /F1 12 Tf 72 100 Td (PLAINKEEP) Tj ET\nq 1 0 0 1 70 700 cm /Near Do Q\nq 1 0 0 1 380 80 cm /Far Do Q";
    let content_id = document.add_object(lopdf::Stream::new(Dictionary::new(), content.to_vec()));
    let pages_id = document.new_object_id();
    let page_id = document.new_object_id();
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
    document.save_to(&mut bytes).expect("rotated form pdf");
    bytes
}

#[test]
fn offline_preflight_and_redact_commands_write_local_files() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ap-preflight-redact-{stamp}"));
    fs::create_dir_all(&dir).unwrap();
    let input_path = dir.join("motion.pdf");
    let report_path = dir.join("preflight.json");
    let output_path = dir.join("redacted.pdf");
    let cert_path = dir.join("certificate.pdf");
    let input = sample_pdf();
    fs::write(&input_path, &input).unwrap();

    run_offline(&[
        "preflight".to_string(),
        "--key".to_string(),
        EVAL_KEY_UNEXPIRED.to_string(),
        "--input".to_string(),
        input_path.display().to_string(),
        "--report".to_string(),
        report_path.display().to_string(),
    ])
    .expect("preflight cli");
    let report = fs::read_to_string(&report_path).unwrap();
    assert!(report.contains("\"needs_ocr\": false"));
    assert!(report.contains("motion.pdf"));

    run_offline(&[
        "redact".to_string(),
        "--key".to_string(),
        EVAL_KEY_UNEXPIRED.to_string(),
        "--input".to_string(),
        input_path.display().to_string(),
        "--output".to_string(),
        output_path.display().to_string(),
        "--cert".to_string(),
        cert_path.display().to_string(),
        "--reason".to_string(),
        "Account number".to_string(),
        "--box".to_string(),
        "1,60,710,120,30".to_string(),
    ])
    .expect("redact cli");
    let redacted = fs::read(&output_path).unwrap();
    let certificate = fs::read(&cert_path).unwrap();
    assert!(!contains_bytes(&stream_plain(&redacted), b"Hello"));
    let verified = verify_certificate_pdf(&certificate, &redacted).expect("cli verify");
    assert_eq!(verified.detail, "Signature matches.");
    let _ = fs::remove_dir_all(&dir);
}

fn tampered_eval_key() -> String {
    let mut key = EVAL_KEY_UNEXPIRED.to_string();
    key.replace_range(10..11, "A");
    key
}

fn assert_absent(paths: &[std::path::PathBuf]) {
    for path in paths {
        assert!(!path.exists(), "{}", path.display());
    }
}

#[test]
fn read_back_mismatch_and_offline_ed25519_cover_desk_paths() {
    let sample = b"desk-local-bytes";
    assert_eq!(sample.len(), 16);
    let short = pdf_engine::confirm_read_back_count(sample.len() as u64, 15).unwrap_err();
    assert_eq!(short, "Hashed byte count 16. Read-back byte count 15.");
    let long = pdf_engine::confirm_read_back_count(sample.len() as u64, 17).unwrap_err();
    assert_eq!(long, "Hashed byte count 16. Read-back byte count 17.");
    pdf_engine::confirm_read_back_count(sample.len() as u64, sample.len() as u64).unwrap();

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ap-desk-ed25519-{stamp}"));
    fs::create_dir_all(&dir).unwrap();
    let input_path = dir.join("motion.pdf");
    let output_path = dir.join("out.pdf");
    let report_path = dir.join("report.json");
    let cert_path = dir.join("certificate.pdf");
    let cache_path = dir.join("entitlement.json");
    fs::write(&input_path, sample).unwrap();

    let manager = LicenseManager::with_cache(cache_path.clone());
    let badge = manager
        .activate_offline_key(EVAL_KEY_UNEXPIRED)
        .expect("local activation");
    assert_eq!(badge, "Evaluation license active.");
    let first_read = fs::read(&cache_path).unwrap();
    let second_read = fs::read(&cache_path).unwrap();
    assert_eq!(first_read, second_read);
    pdf_engine::confirm_read_back_count(first_read.len() as u64, second_read.len() as u64).unwrap();
    assert_eq!(pdf_engine::sha256_hex(&first_read).len(), 64);
    let (active, text) = manager.verify_offline();
    assert!(active);
    assert_eq!(text, "Evaluation license active.");

    let tampered = tampered_eval_key();
    let keys = [
        (tampered.as_str(), "License key is not valid."),
        (EVAL_KEY_EXPIRED, "License key expired."),
    ];
    for (key, message) in keys {
        for module_id in licensing::PRODUCTION_DESK_MODULE_IDS {
            assert_eq!(
                ap_desktop_slint::production_desk::require_module(key, module_id)
                    .unwrap_err()
                    .to_string(),
                message
            );
        }
        assert_eq!(
            scrub_pdf_bytes(sample, key).unwrap_err().to_string(),
            message
        );
        assert_eq!(
            authorize_bates(bates_config("ACME", 1, 4, ""), key)
                .unwrap_err()
                .to_string(),
            message
        );
        assert_eq!(
            inspect_pdf(sample, "motion.pdf", key)
                .unwrap_err()
                .to_string(),
            message
        );
        assert_eq!(
            apply_local_ocr(sample, key, &[]).unwrap_err().to_string(),
            message
        );
        assert_eq!(
            authorize_redaction(
                RedactionSpec {
                    boxes: vec![RedactionBox {
                        page: 1,
                        x: 1.0,
                        y: 1.0,
                        width: 2.0,
                        height: 2.0,
                    }],
                    reason: "Account number".to_string(),
                },
                key,
            )
            .unwrap_err()
            .to_string(),
            message
        );

        let input = input_path.display().to_string();
        let output = output_path.display().to_string();
        let report = report_path.display().to_string();
        let cert = cert_path.display().to_string();
        let rejected = [
            vec![
                "scrub".to_string(),
                "--key".to_string(),
                key.to_string(),
                "--input".to_string(),
                input.clone(),
                "--output".to_string(),
                output.clone(),
                "--report".to_string(),
                report.clone(),
            ],
            vec![
                "preflight".to_string(),
                "--key".to_string(),
                key.to_string(),
                "--input".to_string(),
                input.clone(),
                "--report".to_string(),
                report.clone(),
            ],
            vec![
                "ocr".to_string(),
                "--key".to_string(),
                key.to_string(),
                "--input".to_string(),
                input.clone(),
                "--output".to_string(),
                output.clone(),
                "--text".to_string(),
                "1:ACCOUNT".to_string(),
            ],
            vec![
                "redact".to_string(),
                "--key".to_string(),
                key.to_string(),
                "--input".to_string(),
                input.clone(),
                "--output".to_string(),
                output.clone(),
                "--cert".to_string(),
                cert.clone(),
                "--reason".to_string(),
                "Account number".to_string(),
                "--box".to_string(),
                "1,60,710,120,30".to_string(),
            ],
        ];
        for args in rejected {
            let err = run_offline(&args).unwrap_err();
            assert_eq!(err.to_string(), message);
        }
        assert_absent(&[output_path.clone(), report_path.clone(), cert_path.clone()]);
    }

    let grant = licensing::authorize_production_desk(EVAL_KEY_UNEXPIRED).expect("grant");
    assert_eq!(grant.claims.seat, "ALPHA-01");
    for module_id in licensing::PRODUCTION_DESK_MODULE_IDS {
        assert!(grant.allows(module_id));
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn duplicate_paths_and_equal_length_read_back_stay_local() {
    let err = run_offline(&[
        "stamp".to_string(),
        "--output".to_string(),
        "out.pdf".to_string(),
        "--output".to_string(),
        "other.pdf".to_string(),
        "--key".to_string(),
        EVAL_KEY_UNEXPIRED.to_string(),
        "--input".to_string(),
        "in.pdf".to_string(),
        "--prefix".to_string(),
        "EX".to_string(),
        "--start".to_string(),
        "1".to_string(),
        "--padding".to_string(),
        "4".to_string(),
    ])
    .unwrap_err();
    assert_eq!(err.to_string(), "Duplicate --output.");

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ap-desk-edges-{stamp}"));
    fs::create_dir_all(&dir).unwrap();
    let output = dir.join("stamped.pdf");
    let input = sample_pdf_pages(1);
    let stamped = stamp_pdf_bytes(
        &input,
        EVAL_KEY_UNEXPIRED,
        bates_config("EX", 1, 4, ""),
        "motion.pdf",
        output.to_str().unwrap(),
        None,
    )
    .expect("stamp");
    let mut same_length = stamped.bytes.clone();
    same_length[0] ^= 0x01;
    let mismatch = confirm_index_digests(
        &stamped.row,
        &input,
        &input,
        &stamped.bytes,
        &same_length,
    )
    .unwrap_err();
    assert_eq!(
        mismatch.to_string(),
        "Read-back bytes do not match the hashed bytes."
    );
    let same_path = run_offline(&[
        "stamp".to_string(),
        "--key".to_string(),
        EVAL_KEY_UNEXPIRED.to_string(),
        "--input".to_string(),
        dir.join("in.pdf").display().to_string(),
        "--output".to_string(),
        output.display().to_string(),
        "--manifest".to_string(),
        output.display().to_string(),
        "--prefix".to_string(),
        "EX".to_string(),
        "--start".to_string(),
        "1".to_string(),
        "--padding".to_string(),
        "4".to_string(),
    ])
    .unwrap_err();
    assert_eq!(
        same_path.to_string(),
        "Output and manifest must be different files."
    );
    assert!(!output.exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ocr_backends_and_frcp_review_leads_enforce_non_certification() {
    assert_eq!(OcrBackend::WindowsMediaOcr.tier(), 1);
    assert_eq!(OcrBackend::AppleVision.tier(), 1);
    assert_eq!(OcrBackend::OcrsRten.tier(), 2);
    assert_eq!(OcrBackend::Tesseract55.tier(), 3);
    assert_eq!(OcrBackend::RapidOcr.tier(), 3);

    let tier3_default = Tier3CliOcrEngine::tesseract(OcrRuntimeOptions::default());
    assert!(!tier3_default.is_available());
    let tier3_err = tier3_default
        .recognize_png_bytes(1, b"png")
        .unwrap_err()
        .to_string();
    assert!(tier3_err.contains("explicit opt-in"));

    let tier2 = OcrsRtenEngine::default();
    assert!(!tier2.is_available());

    let apple = AppleVisionOcrEngine;
    if cfg!(not(target_os = "macos")) {
        assert!(!apple.is_available());
    }

    let pdfium = PdfiumRasterizer::default();
    let pdfium_err = pdfium
        .rasterize_pdf_pages(&sample_pdf(), 150)
        .unwrap_err()
        .to_string();
    assert!(pdfium_err.contains("lopdf 0.34.0"));

    let spans = vec![
        OcrSpan {
            text: "Taxpayer SSN 123-45-6789 and EIN 12-3456789".to_string(),
            page: 1,
            bounding_box: OcrBoundingBox {
                x: 10.0,
                y: 20.0,
                width: 220.0,
                height: 16.0,
            },
        },
        OcrSpan {
            text: "Acct # 4412-8890-1123 DOB 04/19/1988".to_string(),
            page: 1,
            bounding_box: OcrBoundingBox {
                x: 10.0,
                y: 44.0,
                width: 250.0,
                height: 16.0,
            },
        },
        OcrSpan {
            text: "Minor child Emma Johnson born January 15, 2014".to_string(),
            page: 2,
            bounding_box: OcrBoundingBox {
                x: 12.0,
                y: 60.0,
                width: 260.0,
                height: 16.0,
            },
        },
    ];
    let leads = detect_frcp_review_leads(&spans, &["Emma Johnson".to_string()]);
    assert!(leads.iter().any(|l| l.category == FrcpCategory::SsnOrTin));
    assert!(leads
        .iter()
        .any(|l| l.category == FrcpCategory::AccountNumber));
    assert!(leads
        .iter()
        .any(|l| l.category == FrcpCategory::FullBirthDate));
    assert!(leads.iter().any(|l| l.category == FrcpCategory::MinorName));
    assert!(!leads.is_empty());
    for lead in &leads {
        assert!(lead.review_lead_only);
        assert_eq!(lead.warning, FRCP_NON_CERTIFICATION_WARNING);
    }
}

#[test]
fn benchmark_20page_ocr_fixture_per_tier_recall_and_latency() {
    let fixture_dir = std::env::temp_dir().join("ap-ocr-20page");
    if !fixture_dir.exists() {
        eprintln!(
            "Skipping 20-page OCR benchmark: {} not present.",
            fixture_dir.display()
        );
        return;
    }

    let mut pages = Vec::new();
    for page_num in 1..=20u32 {
        let path = fixture_dir.join(format!("page_{page_num:02}.png"));
        if path.exists() {
            let bytes = fs::read(&path).expect("read fixture page");
            pages.push((page_num, bytes));
        }
    }
    assert_eq!(pages.len(), 20, "expected 20 PNG pages in ap-ocr-20page");

    let minor_names = vec![
        "Emma Johnson".to_string(),
        "Liam Miller".to_string(),
        "Ava Davis".to_string(),
    ];

    // Tier 1: Windows.Media.Ocr (or Apple Vision on macOS)
    let tier1_win = WindowsMediaOcrEngine;
    if tier1_win.is_available() {
        let started = std::time::Instant::now();
        let mut all_spans = Vec::new();
        let mut pages_with_text = 0u32;
        for (page_num, png_bytes) in &pages {
            if let Ok(spans) = tier1_win.recognize_png_bytes(*page_num, png_bytes) {
                if !spans.is_empty() {
                    pages_with_text += 1;
                }
                all_spans.extend(spans);
            }
        }
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        let leads = detect_frcp_review_leads(&all_spans, &minor_names);
        for lead in &leads {
            assert!(lead.review_lead_only);
            assert_eq!(lead.warning, FRCP_NON_CERTIFICATION_WARNING);
        }
        let ssn_leads = leads
            .iter()
            .filter(|l| l.category == FrcpCategory::SsnOrTin)
            .count();
        let acct_leads = leads
            .iter()
            .filter(|l| l.category == FrcpCategory::AccountNumber)
            .count();
        let dob_leads = leads
            .iter()
            .filter(|l| l.category == FrcpCategory::FullBirthDate)
            .count();
        let minor_leads = leads
            .iter()
            .filter(|l| l.category == FrcpCategory::MinorName)
            .count();
        let page_recall = f64::from(pages_with_text) / 20.0;
        println!(
            "[OCR Benchmark] Tier 1 ({}): pages_with_text={}/20 (recall={:.2}), spans={}, total_ms={:.2}, ms_per_page={:.2}, leads={} (ssn={}, acct={}, dob={}, minor={}) [review_lead_only=true; not 100% coverage]",
            tier1_win.backend().name(),
            pages_with_text,
            page_recall,
            all_spans.len(),
            elapsed_ms,
            elapsed_ms / 20.0,
            leads.len(),
            ssn_leads,
            acct_leads,
            dob_leads,
            minor_leads,
        );
        assert!(pages_with_text > 0, "Tier 1 should extract text from fixture pages");
    } else {
        println!(
            "[OCR Benchmark] Tier 1 ({}): unavailable on this host",
            tier1_win.backend().name()
        );
    }

    // Tier 2: ocrs / rten (feature-gated)
    let tier2 = OcrsRtenEngine::default();
    println!(
        "[OCR Benchmark] Tier 2 ({}): compiled={}, available={} (recall=N/A, latency=N/A)",
        tier2.backend().name(),
        tier2.backend().is_compiled(),
        tier2.is_available()
    );

    // Tier 3: Tesseract 5.5 / RapidOCR (explicit opt-in)
    let tier3 = Tier3CliOcrEngine::tesseract(OcrRuntimeOptions {
        allow_tier3_fallback: true,
        ..Default::default()
    });
    println!(
        "[OCR Benchmark] Tier 3 ({}): compiled={}, available={} (recall=N/A, latency=N/A)",
        tier3.backend().name(),
        tier3.backend().is_compiled(),
        tier3.is_available()
    );
}
