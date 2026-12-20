//! Integration coverage for the offline load file workbench.
//!
//! Author: Alan Woodyard.

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use ap_desktop_slint::production_desk::bates_stamp::{
    stamp_set, BatesConfig, ProductionManifest, StampSource,
};
use ap_desktop_slint::licensing::LicenseManager;
use ap_desktop_slint::production_desk::load_file::{
    convert_dat_to_path, decode_load_file_bytes, emit_from_manifest, emit_manifest_to_folder,
    parse_dat, parse_jsonl, parse_opt, parse_rfc4180_csv, summarize_validation_report, to_jsonl,
    to_rfc4180_csv, validate_load_files, validation_report_json, DatDelimiters, LoadFileReport,
};
use ap_desktop_slint::production_desk::run_offline;
use lopdf::{Dictionary, Document, Object};

const EVAL_KEY_UNEXPIRED: &str = "PMRGK-6DQEI-5CEMR-QGI3S-2MJRF-UYDCI-RMEJU-WC5BC-HIRDE-MBSGY-WTCMJ-NGAYS-ELBCO-NSWC5-BCHIR-ECTCQ-JBAS2-MBREI-WCE5D-ZOBSS-EORCO-RZGSY-LMEIW-CE5RC-HIYX2-LUJ2E-PZ5O3-VFVKT-GKYXW-4D322-52S7T-QC3VD-KSEDV-PNNFQ-KPBPC-WCFN2-OA5AL-ZDGY2-YAW7J-PZ2AY-F2JFY-JSPXU-DIISX-YDWZX-PC2UW-ZBQY";

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ap-load-file-{label}-{stamp}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn concordance_dat(rows: &[Vec<&str>], delimiters: DatDelimiters) -> String {
    let mut out = String::new();
    for row in rows {
        for (index, field) in row.iter().enumerate() {
            if index > 0 {
                out.push(delimiters.column);
            }
            out.push(delimiters.quote);
            for ch in field.chars() {
                if ch == delimiters.quote {
                    out.push(delimiters.quote);
                }
                out.push(ch);
            }
            out.push(delimiters.quote);
        }
        out.push(delimiters.newline);
        out.push_str("\r\n");
    }
    out
}

fn utf8_bom_bytes(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(text.as_bytes());
    bytes
}

fn windows_1252_dat() -> Vec<u8> {
    let mut bytes = Vec::new();
    let quote = 0xFEu8;
    let column = 0x14u8;
    let newline = 0xAEu8;
    let headers = [b"BEGDOC".as_slice(), b"ENDDOC", b"NOTE"];
    for (index, header) in headers.iter().enumerate() {
        if index > 0 {
            bytes.push(column);
        }
        bytes.push(quote);
        bytes.extend_from_slice(header);
        bytes.push(quote);
    }
    bytes.push(newline);
    bytes.extend_from_slice(b"\r\n");
    bytes.push(quote);
    bytes.extend_from_slice(b"ABC001");
    bytes.push(quote);
    bytes.push(column);
    bytes.push(quote);
    bytes.extend_from_slice(b"ABC001");
    bytes.push(quote);
    bytes.push(column);
    bytes.push(quote);
    bytes.extend_from_slice(&[0x80, b' ', 0x93]);
    bytes.extend_from_slice(b"quoted");
    bytes.push(0x94);
    bytes.push(quote);
    bytes.push(newline);
    bytes.extend_from_slice(b"\r\n");
    bytes
}

fn sample_opt() -> &'static str {
    "ABC001,VOL001,IMAGES/ABC001.tif,Y,,,2\r\nABC002,VOL001,IMAGES/ABC002.tif,,,,\r\nABC003,VOL001,IMAGES/ABC003.tif,Y,,,1\r\n"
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

fn row_map(headers: &[String], row: &[String]) -> Vec<(String, String)> {
    headers
        .iter()
        .enumerate()
        .map(|(index, header)| (header.clone(), row.get(index).cloned().unwrap_or_default()))
        .collect()
}

#[test]
fn parses_concordance_dat_opt_bom_and_windows_1252() {
    let delimiters = DatDelimiters::default();
    let text = concordance_dat(
        &[
            vec!["BEGDOC", "ENDDOC", "NOTE", "BODY"],
            vec![
                "ABC001",
                "ABC002",
                "He said \u{00FE}hold\u{00FE}",
                "line one\nline two",
            ],
            vec!["ABC003", "ABC003", "plain", "tail"],
        ],
        delimiters,
    );
    let parsed = parse_dat(&utf8_bom_bytes(&text)).expect("utf8 bom dat");
    assert_eq!(parsed.headers, vec!["BEGDOC", "ENDDOC", "NOTE", "BODY"]);
    assert_eq!(parsed.rows.len(), 2);
    assert_eq!(parsed.rows[0][2], "He said \u{00FE}hold\u{00FE}");
    assert_eq!(parsed.rows[0][3], "line one\nline two");
    assert_eq!(parsed.delimiters.column, '\u{0014}');
    assert_eq!(parsed.delimiters.quote, '\u{00FE}');
    assert_eq!(parsed.delimiters.newline, '\u{00AE}');

    let decoded = decode_load_file_bytes(&windows_1252_dat()).expect("win1252");
    assert!(decoded.contains('\u{20AC}'));
    assert!(decoded.contains('\u{201C}'));
    let win = parse_dat(&windows_1252_dat()).expect("win1252 dat");
    assert_eq!(win.rows[0][0], "ABC001");
    assert!(win.rows[0][2].contains('\u{20AC}'));
    assert!(win.rows[0][2].contains('\u{201C}'));

    let opt = parse_opt(sample_opt().as_bytes()).expect("opt");
    assert_eq!(opt.rows.len(), 3);
    assert_eq!(opt.rows[0].page_id, "ABC001");
    assert_eq!(opt.rows[0].doc_break, "Y");
    assert_eq!(opt.rows[1].doc_break, "");
    assert_eq!(opt.rows[2].page_count, "1");

    let mut utf16 = vec![0xFF, 0xFE];
    for unit in "ABC001,VOL001,IMAGES/ABC001.tif,Y,,,1\r\n".encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    let utf16_opt = parse_opt(&utf16).expect("utf16 opt");
    assert_eq!(utf16_opt.rows[0].volume, "VOL001");
}

#[test]
fn validation_catches_drift_gaps_families_paths_and_opt_breaks() {
    let dir = temp_dir("validate");
    let present = dir.join("native").join("ABC001.txt");
    fs::create_dir_all(present.parent().unwrap()).unwrap();
    fs::write(&present, b"native").unwrap();

    let delimiters = DatDelimiters::default();
    let good = parse_dat(
        concordance_dat(
            &[
                vec!["BEGDOC", "ENDDOC", "BEGATTACH", "ENDATTACH", "NATIVELINK"],
                vec!["ABC001", "ABC002", "ABC001", "ABC003", "native/ABC001.txt"],
                vec!["ABC003", "ABC003", "ABC001", "ABC003", "native/ABC001.txt"],
            ],
            delimiters,
        )
        .as_bytes(),
    )
    .expect("good dat");
    let good_opt = parse_opt(
        b"ABC001,VOL001,native/ABC001.txt,Y,,,2\r\nABC002,VOL001,native/ABC001.txt,,,,\r\nABC003,VOL001,native/ABC001.txt,Y,,,1\r\n",
    )
    .expect("good opt");
    let clean = validate_load_files(&good, Some(&good_opt), Some(dir.as_path()));
    assert!(clean.ok, "{:?}", clean.issues);

    let drift = parse_dat(
        concordance_dat(
            &[vec!["BEGDOC", "ENDDOC", "NOTE"], vec!["ABC001", "ABC001"]],
            delimiters,
        )
        .as_bytes(),
    )
    .expect("drift dat");
    let drift_report = validate_load_files(&drift, None, None);
    assert!(drift_report
        .issues
        .iter()
        .any(|issue| issue.kind == "column_drift"));

    let gap = parse_dat(
        concordance_dat(
            &[
                vec!["BEGNO", "ENDNO"],
                vec!["ABC001", "ABC001"],
                vec!["ABC003", "ABC003"],
            ],
            delimiters,
        )
        .as_bytes(),
    )
    .expect("gap dat");
    let gap_report = validate_load_files(&gap, None, None);
    assert!(gap_report
        .issues
        .iter()
        .any(|issue| issue.kind == "bates_gap"));

    let family = parse_dat(
        concordance_dat(
            &[
                vec!["BEGDOC", "ENDDOC", "BEGATTACH", "ENDATTACH"],
                vec!["ABC001", "ABC001", "ABC001", "ABC009"],
                vec!["ABC002", "ABC002", "ABC001", "ABC002"],
            ],
            delimiters,
        )
        .as_bytes(),
    )
    .expect("family dat");
    let family_report = validate_load_files(&family, None, None);
    assert!(family_report
        .issues
        .iter()
        .any(|issue| issue.kind == "family_range"));

    let missing = parse_dat(
        concordance_dat(
            &[
                vec!["BEGDOC", "ENDDOC", "NATIVELINK"],
                vec!["ABC001", "ABC001", "native/missing.txt"],
            ],
            delimiters,
        )
        .as_bytes(),
    )
    .expect("missing dat");
    let missing_report = validate_load_files(&missing, None, Some(dir.as_path()));
    assert!(missing_report
        .issues
        .iter()
        .any(|issue| issue.kind == "missing_path"));

    let mismatch_opt = parse_opt(b"ABC001,VOL001,native/ABC001.txt,Y,,,1\r\n").expect("opt");
    let mismatch = validate_load_files(&good, Some(&mismatch_opt), None);
    assert!(mismatch
        .issues
        .iter()
        .any(|issue| issue.kind == "opt_break"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn jsonl_and_csv_conversion_round_trip() {
    let delimiters = DatDelimiters::default();
    let dat = parse_dat(
        concordance_dat(
            &[
                vec!["BEGDOC", "NOTE", "BODY"],
                vec!["ABC001", "He said \"hold\"", "line one\nline two"],
                vec!["ABC002", "plain, value", "tail"],
            ],
            delimiters,
        )
        .as_bytes(),
    )
    .expect("dat");

    let jsonl = to_jsonl(&dat).expect("jsonl");
    let jsonl_again = to_jsonl(&dat).expect("jsonl again");
    assert_eq!(jsonl, jsonl_again);
    let from_jsonl = parse_jsonl(&jsonl).expect("parse jsonl");
    assert_eq!(from_jsonl.rows.len(), dat.rows.len());
    for (index, row) in dat.rows.iter().enumerate() {
        let original = row_map(&dat.headers, row);
        let restored_row = from_jsonl
            .headers
            .iter()
            .map(|header| {
                let position = from_jsonl
                    .headers
                    .iter()
                    .position(|name| name == header)
                    .unwrap();
                (
                    header.clone(),
                    from_jsonl.rows[index]
                        .get(position)
                        .cloned()
                        .unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>();
        for (header, value) in original {
            let found = restored_row
                .iter()
                .find(|(name, _)| name == &header)
                .map(|(_, item)| item.as_str())
                .unwrap();
            assert_eq!(found, value, "{header}");
        }
    }

    let csv = to_rfc4180_csv(&dat).expect("csv");
    let csv_again = to_rfc4180_csv(&dat).expect("csv again");
    assert_eq!(csv, csv_again);
    assert!(csv.windows(2).any(|window| window == b"\r\n"));
    let from_csv = parse_rfc4180_csv(&csv).expect("parse csv");
    assert_eq!(from_csv.headers, dat.headers);
    assert_eq!(from_csv.rows, dat.rows);

    let dir = temp_dir("convert");
    let dat_path = dir.join("in.dat");
    let jsonl_path = dir.join("out.jsonl");
    let csv_path = dir.join("out.csv");
    fs::write(
        &dat_path,
        concordance_dat(
            &[vec!["BEGDOC", "NOTE"], vec!["ABC001", "He said \"hold\""]],
            delimiters,
        ),
    )
    .unwrap();
    run_offline(&[
        "loadfile".to_string(),
        "convert".to_string(),
        "--dat".to_string(),
        dat_path.display().to_string(),
        "--format".to_string(),
        "jsonl".to_string(),
        "--out".to_string(),
        jsonl_path.display().to_string(),
    ])
    .expect("convert jsonl");
    run_offline(&[
        "loadfile".to_string(),
        "convert".to_string(),
        "--dat".to_string(),
        dat_path.display().to_string(),
        "--format".to_string(),
        "csv".to_string(),
        "--out".to_string(),
        csv_path.display().to_string(),
    ])
    .expect("convert csv");
    let written_jsonl = parse_jsonl(&fs::read(&jsonl_path).unwrap()).expect("written jsonl");
    let written_csv = parse_rfc4180_csv(&fs::read(&csv_path).unwrap()).expect("written csv");
    assert_eq!(written_csv.rows[0][1], "He said \"hold\"");
    assert_eq!(
        written_jsonl
            .headers
            .iter()
            .position(|header| header == "NOTE")
            .map(|index| written_jsonl.rows[0][index].as_str()),
        Some("He said \"hold\"")
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn emit_from_manifest_and_cli_respect_the_load_file_key() {
    let dir = temp_dir("emit");
    let input_path = dir.join("motion.pdf");
    let output_path = dir.join("stamped.pdf");
    let manifest_path = dir.join("index.json");
    let dat_path = dir.join("VOL001.dat");
    let opt_path = dir.join("VOL001.opt");
    let bad_dat = dir.join("bad.dat");
    let bad_opt = dir.join("bad.opt");
    let input = sample_pdf();
    fs::write(&input_path, &input).unwrap();

    let set = stamp_set(
        &[StampSource {
            source_name: "motion.pdf",
            output_path: output_path.to_str().unwrap(),
            bytes: &input,
            page_range: None,
        }],
        EVAL_KEY_UNEXPIRED,
        BatesConfig {
            prefix: "ABC".to_string(),
            start_number: 1,
            padding: 3,
            suffix: String::new(),
        },
    )
    .expect("stamp set");
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&set.manifest).unwrap(),
    )
    .unwrap();

    let denied = emit_from_manifest(&set.manifest, "VOL001", "not-a-key").unwrap_err();
    assert_eq!(denied.to_string(), "License key is not valid.");

    let emitted = emit_from_manifest(&set.manifest, "VOL001", EVAL_KEY_UNEXPIRED).expect("emit");
    let again =
        emit_from_manifest(&set.manifest, "VOL001", EVAL_KEY_UNEXPIRED).expect("emit again");
    assert_eq!(emitted.dat_bytes, again.dat_bytes);
    assert_eq!(emitted.opt_bytes, again.opt_bytes);
    assert!(emitted.dat_bytes.contains(&0x14));
    assert!(emitted.dat_bytes.contains(&0xFE));
    let parsed_dat = parse_dat(&emitted.dat_bytes).expect("emitted dat");
    let parsed_opt = parse_opt(&emitted.opt_bytes).expect("emitted opt");
    assert_eq!(parsed_dat.rows[0][0], "ABC001");
    assert_eq!(parsed_opt.rows[0].doc_break, "Y");
    assert_eq!(parsed_opt.rows[0].volume, "VOL001");
    let report = validate_load_files(&parsed_dat, Some(&parsed_opt), None);
    assert!(report.ok, "{:?}", report.issues);

    let cli_denied = run_offline(&[
        "loadfile".to_string(),
        "emit".to_string(),
        "--manifest".to_string(),
        manifest_path.display().to_string(),
        "--volume".to_string(),
        "VOL001".to_string(),
        "--out-dat".to_string(),
        bad_dat.display().to_string(),
        "--out-opt".to_string(),
        bad_opt.display().to_string(),
        "--key".to_string(),
        "not-a-key".to_string(),
    ])
    .unwrap_err();
    assert_eq!(cli_denied.to_string(), "License key is not valid.");
    assert!(!bad_dat.exists());
    assert!(!bad_opt.exists());

    run_offline(&[
        "loadfile".to_string(),
        "emit".to_string(),
        "--manifest".to_string(),
        manifest_path.display().to_string(),
        "--volume".to_string(),
        "VOL001".to_string(),
        "--out-dat".to_string(),
        dat_path.display().to_string(),
        "--out-opt".to_string(),
        opt_path.display().to_string(),
        "--key".to_string(),
        EVAL_KEY_UNEXPIRED.to_string(),
    ])
    .expect("cli emit");
    assert!(dat_path.exists());
    assert!(opt_path.exists());
    let cli_dat = parse_dat(&fs::read(&dat_path).unwrap()).expect("cli dat");
    assert_eq!(cli_dat.rows.len(), 1);

    let loaded: ProductionManifest =
        serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    assert_eq!(loaded.rows[0].bates_start, "ABC001");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn workbench_helpers_summarize_convert_and_emit_locally() {
    let delimiters = DatDelimiters::default();
    let dat = parse_dat(
        concordance_dat(
            &[
                vec!["BEGNO", "ENDNO"],
                vec!["ABC001", "ABC001"],
                vec!["ABC003", "ABC003"],
            ],
            delimiters,
        )
        .as_bytes(),
    )
    .expect("gap dat");
    let report = validate_load_files(&dat, None, None);
    let summary = summarize_validation_report(&report);
    assert!(summary.contains("DAT rows: 2. OPT rows: 0."));
    assert!(summary.contains("Errors:"));
    assert!(summary.contains("Warnings: 0."));
    assert!(summary.contains("Bates findings:"));
    assert!(summary.contains("OPT findings: 0."));
    assert!(summary.contains("Disk path findings: 0."));
    let json = validation_report_json(&report).expect("report json");
    let decoded: LoadFileReport = serde_json::from_slice(&json).expect("decode report");
    assert_eq!(decoded.dat_rows, 2);
    assert!(!decoded.ok);

    let dir = temp_dir("workbench");
    let dat_path = dir.join("in.dat");
    let jsonl_path = dir.join("out.jsonl");
    let csv_path = dir.join("out.csv");
    fs::write(
        &dat_path,
        concordance_dat(
            &[vec!["BEGDOC", "NOTE"], vec!["ABC001", "He said \"hold\""]],
            delimiters,
        ),
    )
    .unwrap();
    convert_dat_to_path(
        dat_path.to_str().unwrap(),
        "JSONL",
        jsonl_path.to_str().unwrap(),
    )
    .expect("convert jsonl");
    convert_dat_to_path(
        dat_path.to_str().unwrap(),
        "CSV",
        csv_path.to_str().unwrap(),
    )
    .expect("convert csv");
    let written_jsonl = parse_jsonl(&fs::read(&jsonl_path).unwrap()).expect("written jsonl");
    let written_csv = parse_rfc4180_csv(&fs::read(&csv_path).unwrap()).expect("written csv");
    assert_eq!(written_csv.rows[0][1], "He said \"hold\"");
    assert_eq!(
        written_jsonl
            .headers
            .iter()
            .position(|header| header == "NOTE")
            .map(|index| written_jsonl.rows[0][index].as_str()),
        Some("He said \"hold\"")
    );

    let input_path = dir.join("motion.pdf");
    let output_path = dir.join("stamped.pdf");
    let manifest_path = dir.join("index.json");
    let emit_dir = dir.join("emit");
    fs::create_dir_all(&emit_dir).unwrap();
    let input = sample_pdf();
    fs::write(&input_path, &input).unwrap();
    let set = stamp_set(
        &[StampSource {
            source_name: "motion.pdf",
            output_path: output_path.to_str().unwrap(),
            bytes: &input,
            page_range: None,
        }],
        EVAL_KEY_UNEXPIRED,
        BatesConfig {
            prefix: "ABC".to_string(),
            start_number: 1,
            padding: 3,
            suffix: String::new(),
        },
    )
    .expect("stamp set");
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&set.manifest).unwrap(),
    )
    .unwrap();

    let denied = emit_manifest_to_folder(
        manifest_path.to_str().unwrap(),
        "VOL001",
        emit_dir.to_str().unwrap(),
        "not-a-key",
    )
    .unwrap_err();
    assert_eq!(denied.to_string(), "License key is not valid.");
    assert!(!emit_dir.join("VOL001.dat").exists());
    assert!(!emit_dir.join("VOL001.opt").exists());

    let missing = emit_manifest_to_folder(
        manifest_path.to_str().unwrap(),
        "VOL001",
        emit_dir.to_str().unwrap(),
        "",
    )
    .unwrap_err();
    assert_eq!(missing.to_string(), "No license key on this computer.");
    assert!(!emit_dir.join("VOL001.dat").exists());
    assert!(!emit_dir.join("VOL001.opt").exists());

    emit_manifest_to_folder(
        manifest_path.to_str().unwrap(),
        "VOL001",
        emit_dir.to_str().unwrap(),
        EVAL_KEY_UNEXPIRED,
    )
    .expect("emit folder");
    assert!(emit_dir.join("VOL001.dat").exists());
    assert!(emit_dir.join("VOL001.opt").exists());

    let cache_path = dir.join("license.json");
    let mgr = LicenseManager::with_cache(cache_path);
    assert_eq!(
        mgr.cached_offline_key().unwrap_err(),
        "No license key on this computer."
    );
    mgr.activate_offline_key(EVAL_KEY_UNEXPIRED)
        .expect("activate");
    let stored = mgr.cached_offline_key().expect("cached key");
    assert!(!stored.is_empty());
    let _ = fs::remove_dir_all(&dir);
}
