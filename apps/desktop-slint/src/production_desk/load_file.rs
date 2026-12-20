//! Offline Concordance DAT and Opticon OPT load files.
//!
//! Bytes decode as UTF-8, UTF-16LE, or Windows-1252.
//! DAT rows use the Concordance column, quote, newline, and multi-value marks.
//! OPT rows carry the seven Opticon columns and a Y document break.
//! Validation reports column drift, Bates gaps, family ranges, OPT breaks, and missing paths.
//! JSONL and RFC 4180 CSV converters keep embedded quotes and multi-line text.
//! Emit checks the load_file module id before it returns DAT and OPT bytes.
//! Author: Alan Woodyard.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::licensing;
use crate::production_desk::bates_stamp::ProductionManifest;

use super::DeskError;

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
const UTF16LE_BOM: &[u8] = &[0xFF, 0xFE];

const WIN1252_80_9F: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

const PATH_COLUMNS: [&str; 12] = [
    "NATIVE",
    "NATIVELINK",
    "NATIVEPATH",
    "TEXT",
    "TEXTPATH",
    "TEXTLINK",
    "OCRPATH",
    "IMAGE",
    "IMAGEPATH",
    "FILEPATH",
    "PATH",
    "LINK",
];

/// Concordance DAT marks. Defaults are column 0x14, quote 0xFE, newline 0xAE, multi-value 0x3B.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatDelimiters {
    pub column: char,
    pub quote: char,
    pub newline: char,
    pub multi_value: char,
}

impl Default for DatDelimiters {
    fn default() -> Self {
        Self {
            column: '\u{0014}',
            quote: '\u{00FE}',
            newline: '\u{00AE}',
            multi_value: '\u{003B}',
        }
    }
}

/// Parsed Concordance DAT table. The first record is the header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatFile {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub delimiters: DatDelimiters,
}

/// One Opticon OPT page row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptRow {
    pub page_id: String,
    pub volume: String,
    pub image_path: String,
    pub doc_break: String,
    pub folder: String,
    pub box_label: String,
    pub page_count: String,
}

/// Parsed Opticon OPT file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptFile {
    pub rows: Vec<OptRow>,
}

/// One validation finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadFileIssue {
    pub kind: String,
    pub detail: String,
    pub row: Option<usize>,
}

/// Validation report for a DAT file and an optional OPT file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadFileReport {
    pub ok: bool,
    pub dat_rows: usize,
    pub opt_rows: usize,
    pub issues: Vec<LoadFileIssue>,
}

/// DAT and OPT bytes produced from a production manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmittedLoadFiles {
    pub dat_bytes: Vec<u8>,
    pub opt_bytes: Vec<u8>,
}

/// Decode load-file bytes as UTF-8, UTF-16LE, or Windows-1252.
pub fn decode_load_file_bytes(bytes: &[u8]) -> Result<String, DeskError> {
    if bytes.starts_with(UTF8_BOM) {
        return decode_utf8(&bytes[UTF8_BOM.len()..]);
    }
    if bytes.starts_with(UTF16LE_BOM) {
        return decode_utf16le(&bytes[UTF16LE_BOM.len()..]);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(text.to_string());
    }
    Ok(decode_windows_1252(bytes))
}

fn decode_utf8(bytes: &[u8]) -> Result<String, DeskError> {
    std::str::from_utf8(bytes)
        .map(|text| text.to_string())
        .map_err(|_| DeskError::Invalid("Load file is not valid UTF-8.".to_string()))
}

fn decode_utf16le(bytes: &[u8]) -> Result<String, DeskError> {
    if bytes.len() % 2 != 0 {
        return Err(DeskError::Invalid(
            "UTF-16LE load file has an odd byte count.".to_string(),
        ));
    }
    let mut units = Vec::with_capacity(bytes.len() / 2);
    let mut index = 0;
    while index < bytes.len() {
        units.push(u16::from_le_bytes([bytes[index], bytes[index + 1]]));
        index += 2;
    }
    String::from_utf16(&units)
        .map_err(|_| DeskError::Invalid("UTF-16LE load file is not valid.".to_string()))
}

fn decode_windows_1252(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for byte in bytes {
        let ch = if (0x80..=0x9F).contains(byte) {
            WIN1252_80_9F[(byte - 0x80) as usize]
        } else {
            char::from(*byte)
        };
        out.push(ch);
    }
    out
}

/// Parse a Concordance DAT file with the default delimiters.
pub fn parse_dat(bytes: &[u8]) -> Result<DatFile, DeskError> {
    parse_dat_with(bytes, DatDelimiters::default())
}

/// Parse a Concordance DAT file with caller-supplied delimiters.
pub fn parse_dat_with(bytes: &[u8], delimiters: DatDelimiters) -> Result<DatFile, DeskError> {
    let text = decode_load_file_bytes(bytes)?;
    let records = parse_delimited_records(&text, delimiters)?;
    if records.is_empty() {
        return Err(DeskError::Invalid(
            "DAT file needs a header row.".to_string(),
        ));
    }
    let headers = records[0]
        .iter()
        .map(|value| value.trim().to_string())
        .collect::<Vec<_>>();
    if headers.iter().all(|header| header.is_empty()) {
        return Err(DeskError::Invalid(
            "DAT file needs a header row.".to_string(),
        ));
    }
    Ok(DatFile {
        headers,
        rows: records[1..].to_vec(),
        delimiters,
    })
}

fn parse_delimited_records(
    text: &str,
    delimiters: DatDelimiters,
) -> Result<Vec<Vec<String>>, DeskError> {
    let chars: Vec<char> = text.chars().collect();
    let mut records = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut index = 0;
    let mut in_quotes = false;
    let mut row_started = false;

    while index < chars.len() {
        let ch = chars[index];
        if in_quotes {
            if ch == delimiters.quote {
                if chars.get(index + 1) == Some(&delimiters.quote) {
                    field.push(delimiters.quote);
                    index += 2;
                    continue;
                }
                in_quotes = false;
                index += 1;
                continue;
            }
            field.push(ch);
            index += 1;
            continue;
        }

        if ch == delimiters.quote && field.is_empty() {
            in_quotes = true;
            row_started = true;
            index += 1;
            continue;
        }
        if ch == delimiters.column {
            row.push(std::mem::take(&mut field));
            row_started = true;
            index += 1;
            continue;
        }
        if ch == delimiters.newline || ch == '\n' {
            row.push(std::mem::take(&mut field));
            records.push(std::mem::take(&mut row));
            row_started = false;
            index += 1;
            if ch == '\r' {
                continue;
            }
            if chars.get(index) == Some(&'\r') {
                index += 1;
            }
            if chars.get(index) == Some(&'\n') {
                index += 1;
            }
            continue;
        }
        if ch == '\r' {
            index += 1;
            continue;
        }
        field.push(ch);
        row_started = true;
        index += 1;
    }

    if in_quotes {
        return Err(DeskError::Invalid(
            "DAT field quote is not closed.".to_string(),
        ));
    }
    if row_started || !field.is_empty() || !row.is_empty() {
        row.push(field);
        records.push(row);
    }
    Ok(records)
}

/// Parse a 7-column Opticon OPT file.
pub fn parse_opt(bytes: &[u8]) -> Result<OptFile, DeskError> {
    let text = decode_load_file_bytes(bytes)?;
    let mut rows = Vec::new();
    for (line_index, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        let fields = split_opt_line(line);
        if fields.len() != 7 {
            return Err(DeskError::Invalid(format!(
                "OPT row {} needs 7 columns.",
                line_index + 1
            )));
        }
        rows.push(OptRow {
            page_id: fields[0].clone(),
            volume: fields[1].clone(),
            image_path: fields[2].clone(),
            doc_break: fields[3].clone(),
            folder: fields[4].clone(),
            box_label: fields[5].clone(),
            page_count: fields[6].clone(),
        });
    }
    Ok(OptFile { rows })
}

fn split_opt_line(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut index = 0;
    let mut in_quotes = false;
    while index < chars.len() {
        let ch = chars[index];
        if in_quotes {
            if ch == '"' {
                if chars.get(index + 1) == Some(&'"') {
                    field.push('"');
                    index += 2;
                    continue;
                }
                in_quotes = false;
                index += 1;
                continue;
            }
            field.push(ch);
            index += 1;
            continue;
        }
        if ch == '"' && field.is_empty() {
            in_quotes = true;
            index += 1;
            continue;
        }
        if ch == ',' {
            fields.push(std::mem::take(&mut field));
            index += 1;
            continue;
        }
        field.push(ch);
        index += 1;
    }
    fields.push(field);
    fields
}

/// Check DAT rows, Bates ranges, family ranges, OPT breaks, and disk paths.
pub fn validate_load_files(
    dat: &DatFile,
    opt: Option<&OptFile>,
    root: Option<&Path>,
) -> LoadFileReport {
    let mut issues = Vec::new();
    check_column_drift(dat, &mut issues);
    check_bates_sequence(dat, &mut issues);
    check_family_ranges(dat, &mut issues);
    if let Some(opt) = opt {
        check_opt_breaks(dat, opt, &mut issues);
    }
    if let Some(root) = root {
        check_disk_paths(dat, opt, root, &mut issues);
    }
    LoadFileReport {
        ok: issues.is_empty(),
        dat_rows: dat.rows.len(),
        opt_rows: opt.map(|file| file.rows.len()).unwrap_or(0),
        issues,
    }
}

fn check_column_drift(dat: &DatFile, issues: &mut Vec<LoadFileIssue>) {
    let expected = dat.headers.len();
    for (index, row) in dat.rows.iter().enumerate() {
        if row.len() != expected {
            issues.push(LoadFileIssue {
                kind: "column_drift".to_string(),
                detail: format!(
                    "Row {} has {} columns. Header has {} columns.",
                    index + 1,
                    row.len(),
                    expected
                ),
                row: Some(index + 1),
            });
        }
    }
}

fn check_bates_sequence(dat: &DatFile, issues: &mut Vec<LoadFileIssue>) {
    let Some((begin_idx, end_idx)) = bates_columns(dat) else {
        issues.push(LoadFileIssue {
            kind: "bates_gap".to_string(),
            detail: "DAT header needs BEGNO and ENDNO, or BEGDOC and ENDDOC.".to_string(),
            row: None,
        });
        return;
    };

    let mut parsed = Vec::new();
    for (index, row) in dat.rows.iter().enumerate() {
        let begin = cell(row, begin_idx);
        let end = cell(row, end_idx);
        match (parse_bates(begin), parse_bates(end)) {
            (Some(start), Some(stop)) => {
                if start.prefix != stop.prefix || start.suffix != stop.suffix {
                    issues.push(LoadFileIssue {
                        kind: "bates_gap".to_string(),
                        detail: format!(
                            "Row {} Bates start {} and end {} do not share a prefix.",
                            index + 1,
                            begin,
                            end
                        ),
                        row: Some(index + 1),
                    });
                    continue;
                }
                if stop.number < start.number {
                    issues.push(LoadFileIssue {
                        kind: "bates_gap".to_string(),
                        detail: format!(
                            "Row {} Bates end {} is before start {}.",
                            index + 1,
                            end,
                            begin
                        ),
                        row: Some(index + 1),
                    });
                    continue;
                }
                parsed.push((index + 1, start, stop, begin.to_string(), end.to_string()));
            }
            _ => {
                issues.push(LoadFileIssue {
                    kind: "bates_gap".to_string(),
                    detail: format!(
                        "Row {} Bates values {} and {} are not readable.",
                        index + 1,
                        begin,
                        end
                    ),
                    row: Some(index + 1),
                });
            }
        }
    }

    parsed.sort_by(|left, right| {
        left.1
            .prefix
            .cmp(&right.1.prefix)
            .then_with(|| left.1.suffix.cmp(&right.1.suffix))
            .then_with(|| left.1.number.cmp(&right.1.number))
            .then_with(|| left.0.cmp(&right.0))
    });

    let mut seen_starts = BTreeSet::new();
    for (row, start, _, begin, _) in &parsed {
        let key = format!("{}|{}|{}", start.prefix, start.suffix, start.number);
        if !seen_starts.insert(key) {
            issues.push(LoadFileIssue {
                kind: "bates_duplicate".to_string(),
                detail: format!("Row {row} repeats Bates start {begin}."),
                row: Some(*row),
            });
        }
    }

    for window in parsed.windows(2) {
        let (prev_row, prev_start, prev_end, _, prev_end_text) = &window[0];
        let (row, start, _, begin, _) = &window[1];
        if prev_start.prefix != start.prefix || prev_start.suffix != start.suffix {
            continue;
        }
        if start.number <= prev_end.number {
            issues.push(LoadFileIssue {
                kind: "bates_duplicate".to_string(),
                detail: format!(
                    "Row {row} Bates start {begin} overlaps row {prev_row} ending {prev_end_text}."
                ),
                row: Some(*row),
            });
        } else if start.number != prev_end.number + 1 {
            issues.push(LoadFileIssue {
                kind: "bates_gap".to_string(),
                detail: format!(
                    "Bates gap after row {prev_row} ending {prev_end_text}. Next start is {begin}."
                ),
                row: Some(*row),
            });
        }
    }
}

fn check_family_ranges(dat: &DatFile, issues: &mut Vec<LoadFileIssue>) {
    let Some(beg_attach) = column_index(&dat.headers, "BEGATTACH") else {
        return;
    };
    let Some(end_attach) = column_index(&dat.headers, "ENDATTACH") else {
        issues.push(LoadFileIssue {
            kind: "family_range".to_string(),
            detail: "DAT header has BEGATTACH and needs ENDATTACH.".to_string(),
            row: None,
        });
        return;
    };
    let Some((begin_idx, end_idx)) = bates_columns(dat) else {
        return;
    };

    let mut families: BTreeMap<String, Vec<(usize, String, String, String)>> = BTreeMap::new();
    for (index, row) in dat.rows.iter().enumerate() {
        let family_begin = cell(row, beg_attach).to_string();
        let family_end = cell(row, end_attach).to_string();
        if family_begin.is_empty() && family_end.is_empty() {
            continue;
        }
        if family_begin.is_empty() || family_end.is_empty() {
            issues.push(LoadFileIssue {
                kind: "family_range".to_string(),
                detail: format!("Row {} needs both BEGATTACH and ENDATTACH.", index + 1),
                row: Some(index + 1),
            });
            continue;
        }
        families.entry(family_begin).or_default().push((
            index + 1,
            cell(row, begin_idx).to_string(),
            cell(row, end_idx).to_string(),
            family_end,
        ));
    }

    for (family_begin, members) in families {
        let family_end = members[0].3.clone();
        for (row, _, _, end_attach_value) in &members {
            if end_attach_value != &family_end {
                issues.push(LoadFileIssue {
                    kind: "family_range".to_string(),
                    detail: format!(
                        "Row {row} ENDATTACH {end_attach_value} does not match family {family_begin} ending {family_end}."
                    ),
                    row: Some(*row),
                });
            }
        }
        let parent = members.iter().find(|member| member.1 == family_begin);
        if parent.is_none() {
            issues.push(LoadFileIssue {
                kind: "family_range".to_string(),
                detail: format!("Family {family_begin} has no document that starts on BEGATTACH."),
                row: None,
            });
        }
        let last_end = members
            .iter()
            .map(|member| member.2.clone())
            .max_by(|left, right| bates_order(left, right));
        if last_end.as_deref() != Some(family_end.as_str()) {
            issues.push(LoadFileIssue {
                kind: "family_range".to_string(),
                detail: format!(
                    "Family {family_begin} ENDATTACH {family_end} does not match the last document end."
                ),
                row: None,
            });
        }
        if let (Some(start), Some(stop)) = (parse_bates(&family_begin), parse_bates(&family_end)) {
            if stop.number < start.number
                || start.prefix != stop.prefix
                || start.suffix != stop.suffix
            {
                issues.push(LoadFileIssue {
                    kind: "family_range".to_string(),
                    detail: format!(
                        "Family {family_begin} to {family_end} is not a forward Bates range."
                    ),
                    row: None,
                });
            }
        }
    }
}

fn check_opt_breaks(dat: &DatFile, opt: &OptFile, issues: &mut Vec<LoadFileIssue>) {
    let dat_starts = document_start_ids(dat);
    let opt_breaks: Vec<String> = opt
        .rows
        .iter()
        .filter(|row| row.doc_break.eq_ignore_ascii_case("Y"))
        .map(|row| row.page_id.clone())
        .collect();
    if dat_starts != opt_breaks {
        issues.push(LoadFileIssue {
            kind: "opt_break".to_string(),
            detail: format!(
                "OPT Y document breaks {} do not match DAT document starts {}.",
                join_ids(&opt_breaks),
                join_ids(&dat_starts)
            ),
            row: None,
        });
    }
}

fn check_disk_paths(
    dat: &DatFile,
    opt: Option<&OptFile>,
    root: &Path,
    issues: &mut Vec<LoadFileIssue>,
) {
    let path_indexes: Vec<usize> = dat
        .headers
        .iter()
        .enumerate()
        .filter(|(_, header)| is_path_column(header))
        .map(|(index, _)| index)
        .collect();
    for (row_index, row) in dat.rows.iter().enumerate() {
        for column in &path_indexes {
            let value = cell(row, *column);
            check_one_path(root, value, Some(row_index + 1), issues);
        }
    }
    if let Some(opt) = opt {
        for (row_index, row) in opt.rows.iter().enumerate() {
            check_one_path(root, &row.image_path, Some(row_index + 1), issues);
        }
    }
}

fn check_one_path(root: &Path, value: &str, row: Option<usize>, issues: &mut Vec<LoadFileIssue>) {
    let trimmed = value.trim();
    if trimmed.is_empty() || is_absolute_path(trimmed) {
        return;
    }
    let joined = join_root(root, trimmed);
    if !joined.exists() {
        issues.push(LoadFileIssue {
            kind: "missing_path".to_string(),
            detail: format!("Path {trimmed} is not on disk."),
            row,
        });
    }
}

fn join_root(root: &Path, relative: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for segment in relative.split(['\\', '/']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        path.push(segment);
    }
    path
}

fn is_absolute_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    value.starts_with('/') || value.starts_with('\\') || (bytes.len() >= 2 && bytes[1] == b':')
}

fn is_path_column(header: &str) -> bool {
    let upper = header.trim().to_ascii_uppercase();
    PATH_COLUMNS.iter().any(|name| *name == upper)
}

/// Write DAT rows as JSON Lines. Keys follow the header order.
pub fn to_jsonl(dat: &DatFile) -> Result<Vec<u8>, DeskError> {
    let mut out = String::new();
    for row in &dat.rows {
        out.push('{');
        for (index, header) in dat.headers.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(&json_string(header)?);
            out.push(':');
            out.push_str(&json_string(cell(row, index))?);
        }
        out.push('}');
        out.push('\n');
    }
    Ok(out.into_bytes())
}

fn json_string(value: &str) -> Result<String, DeskError> {
    serde_json::to_string(value)
        .map_err(|err| DeskError::Invalid(format!("Could not encode JSON text: {err}")))
}

/// Write DAT rows as RFC 4180 CSV with a header row.
pub fn to_rfc4180_csv(dat: &DatFile) -> Result<Vec<u8>, DeskError> {
    let mut out = String::new();
    write_csv_row(&mut out, &dat.headers);
    for row in &dat.rows {
        let mut cells = Vec::with_capacity(dat.headers.len());
        for index in 0..dat.headers.len() {
            cells.push(cell(row, index).to_string());
        }
        write_csv_row(&mut out, &cells);
    }
    Ok(out.into_bytes())
}

fn write_csv_row(out: &mut String, cells: &[String]) {
    for (index, cell) in cells.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&csv_escape(cell));
    }
    out.push_str("\r\n");
}

fn csv_escape(value: &str) -> String {
    let needs_quotes = value.contains(',')
        || value.contains('"')
        || value.contains('\n')
        || value.contains('\r')
        || value.contains('\u{0014}')
        || value.contains('\u{00FE}');
    if !needs_quotes {
        return value.to_string();
    }
    let mut out = String::from("\"");
    for ch in value.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

/// Parse RFC 4180 CSV into a DAT-shaped table for round-trip checks.
pub fn parse_rfc4180_csv(bytes: &[u8]) -> Result<DatFile, DeskError> {
    let text = decode_load_file_bytes(bytes)?;
    let records = parse_csv_records(&text)?;
    if records.is_empty() {
        return Err(DeskError::Invalid(
            "CSV file needs a header row.".to_string(),
        ));
    }
    Ok(DatFile {
        headers: records[0].clone(),
        rows: records[1..].to_vec(),
        delimiters: DatDelimiters::default(),
    })
}

fn parse_csv_records(text: &str) -> Result<Vec<Vec<String>>, DeskError> {
    let chars: Vec<char> = text.chars().collect();
    let mut records = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut index = 0;
    let mut in_quotes = false;
    let mut row_started = false;

    while index < chars.len() {
        let ch = chars[index];
        if in_quotes {
            if ch == '"' {
                if chars.get(index + 1) == Some(&'"') {
                    field.push('"');
                    index += 2;
                    continue;
                }
                in_quotes = false;
                index += 1;
                continue;
            }
            field.push(ch);
            index += 1;
            continue;
        }
        if ch == '"' && field.is_empty() {
            in_quotes = true;
            row_started = true;
            index += 1;
            continue;
        }
        if ch == ',' {
            row.push(std::mem::take(&mut field));
            row_started = true;
            index += 1;
            continue;
        }
        if ch == '\n' {
            row.push(std::mem::take(&mut field));
            records.push(std::mem::take(&mut row));
            row_started = false;
            index += 1;
            continue;
        }
        if ch == '\r' {
            index += 1;
            continue;
        }
        field.push(ch);
        row_started = true;
        index += 1;
    }
    if in_quotes {
        return Err(DeskError::Invalid(
            "CSV field quote is not closed.".to_string(),
        ));
    }
    if row_started || !field.is_empty() || !row.is_empty() {
        row.push(field);
        records.push(row);
    }
    Ok(records)
}

/// Parse JSON Lines objects back into a DAT table. Header order follows the first object.
pub fn parse_jsonl(bytes: &[u8]) -> Result<DatFile, DeskError> {
    let text = decode_load_file_bytes(bytes)?;
    let mut headers: Vec<String> = Vec::new();
    let mut rows = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(line).map_err(|err| {
            DeskError::Invalid(format!("JSONL row {} is not valid: {err}", index + 1))
        })?;
        let object = value.as_object().ok_or_else(|| {
            DeskError::Invalid(format!("JSONL row {} must be an object.", index + 1))
        })?;
        if headers.is_empty() {
            headers = object.keys().cloned().collect();
        }
        let mut row = Vec::with_capacity(headers.len());
        for header in &headers {
            let cell = object
                .get(header)
                .and_then(|item| item.as_str())
                .unwrap_or("")
                .to_string();
            row.push(cell);
        }
        rows.push(row);
    }
    if headers.is_empty() {
        return Err(DeskError::Invalid(
            "JSONL file needs at least one object.".to_string(),
        ));
    }
    Ok(DatFile {
        headers,
        rows,
        delimiters: DatDelimiters::default(),
    })
}

/// Write converter output through the local commit path.
pub fn write_converted(path: &str, bytes: &[u8]) -> Result<(), DeskError> {
    super::commit_local_bytes(path, bytes, bytes)
}

/// Emit Concordance DAT and Opticon OPT bytes from a production manifest.
///
/// The load_file module id is checked before any bytes are built.
pub fn emit_from_manifest(
    manifest: &ProductionManifest,
    volume: &str,
    license_key: &str,
) -> Result<EmittedLoadFiles, DeskError> {
    super::require_module(license_key, licensing::MODULE_LOAD_FILE)?;
    crate::production_desk::bates_stamp::verify_manifest(manifest)?;
    if volume.trim().is_empty() {
        return Err(DeskError::Invalid("Volume name is required.".to_string()));
    }
    let dat_bytes = emit_dat(manifest, volume)?;
    let opt_bytes = emit_opt(manifest, volume)?;
    Ok(EmittedLoadFiles {
        dat_bytes,
        opt_bytes,
    })
}

fn emit_dat(manifest: &ProductionManifest, volume: &str) -> Result<Vec<u8>, DeskError> {
    let headers = [
        "BEGDOC",
        "ENDDOC",
        "BEGNO",
        "ENDNO",
        "BEGATTACH",
        "ENDATTACH",
        "PAGECOUNT",
        "VOLUME",
        "FILENAME",
        "NATIVELINK",
        "INPUTSHA256",
        "OUTPUTSHA256",
    ];
    let delimiters = DatDelimiters::default();
    let mut out = Vec::new();
    write_dat_record(
        &mut out,
        &headers.map(|value| value.to_string()),
        delimiters,
    );
    for row in &manifest.rows {
        let record = [
            row.bates_start.clone(),
            row.bates_end.clone(),
            row.bates_start.clone(),
            row.bates_end.clone(),
            row.bates_start.clone(),
            row.bates_end.clone(),
            row.page_count.to_string(),
            volume.to_string(),
            row.output_name.clone(),
            row.output_path.clone(),
            row.input_sha256.clone(),
            row.output_sha256.clone(),
        ];
        write_dat_record(&mut out, &record, delimiters);
    }
    Ok(out)
}

fn write_dat_record(out: &mut Vec<u8>, fields: &[String], delimiters: DatDelimiters) {
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            push_encoded_char(out, delimiters.column);
        }
        push_encoded_char(out, delimiters.quote);
        for ch in field.chars() {
            if ch == delimiters.quote {
                push_encoded_char(out, delimiters.quote);
            }
            push_encoded_char(out, ch);
        }
        push_encoded_char(out, delimiters.quote);
    }
    push_encoded_char(out, delimiters.newline);
    out.extend_from_slice(b"\r\n");
}

fn push_encoded_char(out: &mut Vec<u8>, ch: char) {
    let code = ch as u32;
    if code <= 0x7F {
        out.push(code as u8);
        return;
    }
    if let Some(byte) = windows_1252_byte(ch) {
        out.push(byte);
        return;
    }
    let mut buf = [0u8; 4];
    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
}

fn windows_1252_byte(ch: char) -> Option<u8> {
    if (ch as u32) <= 0xFF && !(0x80..=0x9F).contains(&(ch as u32)) {
        return Some(ch as u8);
    }
    WIN1252_80_9F
        .iter()
        .position(|item| *item == ch)
        .map(|index| 0x80 + index as u8)
}

fn emit_opt(manifest: &ProductionManifest, volume: &str) -> Result<Vec<u8>, DeskError> {
    let mut out = String::new();
    for row in &manifest.rows {
        let pages = page_ids(row)?;
        for (index, page_id) in pages.iter().enumerate() {
            let doc_break = if index == 0 { "Y" } else { "" };
            let page_count = if index == 0 {
                row.page_count.to_string()
            } else {
                String::new()
            };
            let image_path = format!("IMAGES/{page_id}.tif");
            out.push_str(&format!(
                "{},{},{},{},{},{},{}\r\n",
                page_id, volume, image_path, doc_break, "", "", page_count
            ));
        }
    }
    Ok(out.into_bytes())
}

fn page_ids(
    row: &crate::production_desk::bates_stamp::ProductionIndexRow,
) -> Result<Vec<String>, DeskError> {
    let start = parse_bates(&row.bates_start).ok_or_else(|| {
        DeskError::Invalid(format!("Bates start {} is not readable.", row.bates_start))
    })?;
    let mut ids = Vec::with_capacity(row.page_count as usize);
    for offset in 0..row.page_count {
        let number = start
            .number
            .checked_add(offset)
            .ok_or_else(|| DeskError::Invalid("Bates page number is too large.".to_string()))?;
        ids.push(format_bates_parts(
            &start.prefix,
            number,
            start.padding,
            &start.suffix,
        ));
    }
    Ok(ids)
}

fn format_bates_parts(prefix: &str, number: u32, padding: usize, suffix: &str) -> String {
    format!("{prefix}{number:0width$}{suffix}", width = padding)
}

fn bates_columns(dat: &DatFile) -> Option<(usize, usize)> {
    if let (Some(begin), Some(end)) = (
        column_index(&dat.headers, "BEGNO"),
        column_index(&dat.headers, "ENDNO"),
    ) {
        return Some((begin, end));
    }
    match (
        column_index(&dat.headers, "BEGDOC"),
        column_index(&dat.headers, "ENDDOC"),
    ) {
        (Some(begin), Some(end)) => Some((begin, end)),
        _ => None,
    }
}

fn document_start_ids(dat: &DatFile) -> Vec<String> {
    let index = column_index(&dat.headers, "BEGDOC")
        .or_else(|| column_index(&dat.headers, "BEGNO"))
        .or_else(|| column_index(&dat.headers, "DOCID"));
    match index {
        Some(index) => dat
            .rows
            .iter()
            .map(|row| cell(row, index).to_string())
            .collect(),
        None => Vec::new(),
    }
}

fn column_index(headers: &[String], name: &str) -> Option<usize> {
    headers
        .iter()
        .position(|header| header.eq_ignore_ascii_case(name))
}

fn cell(row: &[String], index: usize) -> &str {
    row.get(index).map(String::as_str).unwrap_or("")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BatesParts {
    prefix: String,
    number: u32,
    padding: usize,
    suffix: String,
}

fn parse_bates(value: &str) -> Option<BatesParts> {
    let chars: Vec<char> = value.chars().collect();
    let mut end = chars.len();
    while end > 0 && !chars[end - 1].is_ascii_digit() {
        end -= 1;
    }
    if end == 0 {
        return None;
    }
    let mut start = end;
    while start > 0 && chars[start - 1].is_ascii_digit() {
        start -= 1;
    }
    let digits: String = chars[start..end].iter().collect();
    let number = digits.parse::<u32>().ok()?;
    Some(BatesParts {
        prefix: chars[..start].iter().collect(),
        number,
        padding: digits.len(),
        suffix: chars[end..].iter().collect(),
    })
}

fn bates_order(left: &str, right: &str) -> std::cmp::Ordering {
    match (parse_bates(left), parse_bates(right)) {
        (Some(left_parts), Some(right_parts)) => left_parts
            .prefix
            .cmp(&right_parts.prefix)
            .then_with(|| left_parts.suffix.cmp(&right_parts.suffix))
            .then_with(|| left_parts.number.cmp(&right_parts.number)),
        _ => left.cmp(right),
    }
}

fn join_ids(ids: &[String]) -> String {
    if ids.is_empty() {
        "none".to_string()
    } else {
        ids.join(", ")
    }
}

/// Read a DAT path from disk and parse it.
pub fn read_dat(path: &str) -> Result<DatFile, DeskError> {
    let bytes = fs::read(path)
        .map_err(|err| DeskError::Invalid(format!("Could not read the DAT file: {err}")))?;
    parse_dat(&bytes)
}

/// Read an OPT path from disk and parse it.
pub fn read_opt(path: &str) -> Result<OptFile, DeskError> {
    let bytes = fs::read(path)
        .map_err(|err| DeskError::Invalid(format!("Could not read the OPT file: {err}")))?;
    parse_opt(&bytes)
}

/// Plain-text summary for the desktop workbench status panel.
pub fn summarize_validation_report(report: &LoadFileReport) -> String {
    let error_count = report.issues.len();
    let warning_count = 0;
    let bates_count = report
        .issues
        .iter()
        .filter(|issue| issue.kind == "bates_gap" || issue.kind == "bates_duplicate")
        .count();
    let opt_count = report
        .issues
        .iter()
        .filter(|issue| issue.kind == "opt_break")
        .count();
    let path_count = report
        .issues
        .iter()
        .filter(|issue| issue.kind == "missing_path")
        .count();
    let headline = if report.ok {
        "Load file validation passed.".to_string()
    } else {
        format!("Load file validation found {error_count} issue(s).")
    };
    let mut lines = vec![
        headline,
        format!(
            "DAT rows: {}. OPT rows: {}.",
            report.dat_rows, report.opt_rows
        ),
        format!("Errors: {error_count}. Warnings: {warning_count}."),
        format!("Bates findings: {bates_count}."),
        format!("OPT findings: {opt_count}."),
        format!("Disk path findings: {path_count}."),
    ];
    for issue in report.issues.iter().take(8) {
        match issue.row {
            Some(row) => lines.push(format!("Row {row}: {}", issue.detail)),
            None => lines.push(issue.detail.clone()),
        }
    }
    if report.issues.len() > 8 {
        lines.push(format!(
            "{} more issue(s) are in the JSON report.",
            report.issues.len() - 8
        ));
    }
    lines.join("\n")
}

/// Pretty JSON bytes for a validation report.
pub fn validation_report_json(report: &LoadFileReport) -> Result<Vec<u8>, DeskError> {
    let body = serde_json::to_string_pretty(report)
        .map_err(|err| DeskError::Invalid(format!("Could not encode the report: {err}")))?;
    Ok(format!("{body}\n").into_bytes())
}

/// Convert a DAT file to JSONL or RFC 4180 CSV and write the output locally.
pub fn convert_dat_to_path(dat_path: &str, format: &str, out_path: &str) -> Result<String, DeskError> {
    if dat_path.trim().is_empty() {
        return Err(DeskError::Invalid("Pick a DAT file.".to_string()));
    }
    if out_path.trim().is_empty() {
        return Err(DeskError::Invalid("Pick an output path.".to_string()));
    }
    if paths_match_local(dat_path, out_path) {
        return Err(DeskError::Invalid(
            "DAT and output must be different files.".to_string(),
        ));
    }
    let dat = read_dat(dat_path)?;
    let normalized = format.trim().to_ascii_lowercase();
    let bytes = match normalized.as_str() {
        "jsonl" => to_jsonl(&dat)?,
        "csv" | "rfc 4180" | "rfc4180" => to_rfc4180_csv(&dat)?,
        _ => {
            return Err(DeskError::Invalid(
                "Format must be JSONL or CSV.".to_string(),
            ))
        }
    };
    write_converted(out_path, &bytes)?;
    Ok(format!("Wrote {normalized} output."))
}

/// Read a production manifest, emit DAT and OPT, and write both files into a folder.
///
/// A missing or invalid license key returns before any output file is created.
pub fn emit_manifest_to_folder(
    manifest_path: &str,
    volume: &str,
    out_folder: &str,
    license_key: &str,
) -> Result<String, DeskError> {
    if license_key.trim().is_empty() {
        return Err(DeskError::Entitlement(
            "No license key on this computer.".to_string(),
        ));
    }
    super::require_module(license_key, licensing::MODULE_LOAD_FILE)?;
    if manifest_path.trim().is_empty() {
        return Err(DeskError::Invalid(
            "Pick a production manifest JSON file.".to_string(),
        ));
    }
    let volume_name = if volume.trim().is_empty() {
        "VOL001"
    } else {
        volume.trim()
    };
    if volume_name.contains(['/', '\\', ':']) {
        return Err(DeskError::Invalid(
            "Volume name must be a file name.".to_string(),
        ));
    }
    if out_folder.trim().is_empty() {
        return Err(DeskError::Invalid("Pick an output folder.".to_string()));
    }
    let manifest_text = fs::read_to_string(manifest_path)
        .map_err(|err| DeskError::Invalid(format!("Could not read the manifest file: {err}")))?;
    let manifest: ProductionManifest = serde_json::from_str(&manifest_text)
        .map_err(|err| DeskError::Invalid(format!("Could not read the manifest: {err}")))?;
    let emitted = emit_from_manifest(&manifest, volume_name, license_key)?;
    let folder = Path::new(out_folder);
    let dat_path = folder.join(format!("{volume_name}.dat"));
    let opt_path = folder.join(format!("{volume_name}.opt"));
    let dat_text = dat_path.to_string_lossy().to_string();
    let opt_text = opt_path.to_string_lossy().to_string();
    if paths_match_local(&dat_text, &opt_text) {
        return Err(DeskError::Invalid(
            "DAT output and OPT output must be different files.".to_string(),
        ));
    }
    super::commit_local_bytes(&dat_text, &emitted.dat_bytes, &emitted.dat_bytes)?;
    if let Err(err) = super::commit_local_bytes(&opt_text, &emitted.opt_bytes, &emitted.opt_bytes) {
        let _ = fs::remove_file(&dat_path);
        return Err(err);
    }
    Ok(format!(
        "Wrote {} and {}.",
        dat_path.display(),
        opt_path.display()
    ))
}

fn paths_match_local(left: &str, right: &str) -> bool {
    path_key_local(left) == path_key_local(right)
}

fn path_key_local(path: &str) -> String {
    let mut parts = Vec::new();
    for segment in path.split(['\\', '/']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        parts.push(segment.to_ascii_lowercase());
    }
    parts.join("/")
}
