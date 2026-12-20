//! Wave 1 production desk.
//!
//! These modules read and write local files. They do not open sockets.
//! Processing mode, audit entries, and sync targets are local records.
//! Author: Alan Woodyard.

pub mod bates_stamp;
pub mod load_file;
pub mod metadata_scrubber;
pub mod preflight_ocr;
pub mod redaction_cert;

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::licensing;
use crate::pdf_engine;

/// Local processing choice recorded with a matter.
///
/// Strict local keeps the record on a local folder.
/// Convenience shared may name a firm target. Neither variant opens a socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessingMode {
    StrictLocalZeroEgress,
    ConvenienceShared,
}

/// Firm role stored on an audit entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorRole {
    Attorney,
    Paralegal,
    Reviewer,
    Producer,
    Custodian,
}

/// One local audit row for a firm user and a pair of file digests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub actor_id: String,
    pub role: ActorRole,
    pub matter_id: String,
    pub input_sha256: String,
    pub output_sha256: String,
    pub mode: ProcessingMode,
}

/// Kind of companion target. The locator is stored text, not a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollaborationKind {
    LocalFolder,
    SelfHostedEndpoint,
    ObjectBucket,
    FirmDrive,
}

/// Named sync target. Callers keep the locator and do not dial it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollaborationTarget {
    pub kind: CollaborationKind,
    pub label: String,
    pub locator: String,
}

/// Local pointer from a matter to a file key on a collaboration target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanionSyncRef {
    pub target: CollaborationTarget,
    pub matter_id: String,
    pub relative_key: String,
}

/// Recorded choice of strict local or convenience shared work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeRecord {
    pub mode: ProcessingMode,
    pub matter_id: String,
    pub sync: Option<CompanionSyncRef>,
}

pub fn make_audit_entry(
    actor_id: &str,
    role: ActorRole,
    matter_id: &str,
    input_sha256: &str,
    output_sha256: &str,
    mode: ProcessingMode,
) -> Result<AuditEntry, DeskError> {
    validate_actor_id(actor_id)?;
    validate_matter_id(matter_id)?;
    require_sha256(input_sha256)?;
    require_sha256(output_sha256)?;
    Ok(AuditEntry {
        actor_id: actor_id.to_string(),
        role,
        matter_id: matter_id.to_string(),
        input_sha256: input_sha256.to_string(),
        output_sha256: output_sha256.to_string(),
        mode,
    })
}

/// Order audit rows by matter, actor, role, digests, and mode.
pub fn order_audit_entries(entries: &mut [AuditEntry]) {
    entries.sort_by(|left, right| {
        left.matter_id
            .cmp(&right.matter_id)
            .then_with(|| left.actor_id.cmp(&right.actor_id))
            .then_with(|| left.role.cmp(&right.role))
            .then_with(|| left.input_sha256.cmp(&right.input_sha256))
            .then_with(|| left.output_sha256.cmp(&right.output_sha256))
            .then_with(|| left.mode.cmp(&right.mode))
    });
}

pub fn collaboration_target(
    kind: CollaborationKind,
    label: &str,
    locator: &str,
) -> Result<CollaborationTarget, DeskError> {
    validate_label(label)?;
    validate_locator(kind, locator)?;
    Ok(CollaborationTarget {
        kind,
        label: label.to_string(),
        locator: locator.to_string(),
    })
}

pub fn companion_sync_ref(
    kind: CollaborationKind,
    label: &str,
    locator: &str,
    matter_id: &str,
    relative_key: &str,
) -> Result<CompanionSyncRef, DeskError> {
    let target = collaboration_target(kind, label, locator)?;
    validate_matter_id(matter_id)?;
    validate_relative_key(relative_key)?;
    Ok(CompanionSyncRef {
        target,
        matter_id: matter_id.to_string(),
        relative_key: relative_key.to_string(),
    })
}

pub fn record_mode(
    mode: ProcessingMode,
    matter_id: &str,
    sync: Option<CompanionSyncRef>,
) -> Result<ModeRecord, DeskError> {
    validate_matter_id(matter_id)?;
    let sync = match sync {
        Some(sync) => Some(companion_sync_ref(
            sync.target.kind,
            &sync.target.label,
            &sync.target.locator,
            &sync.matter_id,
            &sync.relative_key,
        )?),
        None => None,
    };
    if let Some(sync) = &sync {
        if sync.matter_id != matter_id {
            return Err(DeskError::Invalid(
                "Sync matter id must match the mode record.".to_string(),
            ));
        }
        if mode == ProcessingMode::StrictLocalZeroEgress
            && sync.target.kind != CollaborationKind::LocalFolder
        {
            return Err(DeskError::Invalid(
                "Strict local mode records a local folder only.".to_string(),
            ));
        }
    }
    Ok(ModeRecord {
        mode,
        matter_id: matter_id.to_string(),
        sync,
    })
}

pub(crate) fn require_sha256(value: &str) -> Result<(), DeskError> {
    let hex_ok = value.len() == 64
        && value
            .chars()
            .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase());
    if hex_ok {
        Ok(())
    } else {
        Err(DeskError::Invalid(
            "SHA-256 must be 64 lowercase hex characters.".to_string(),
        ))
    }
}

fn validate_actor_id(actor_id: &str) -> Result<(), DeskError> {
    validate_token("Actor id", actor_id)
}

fn validate_matter_id(matter_id: &str) -> Result<(), DeskError> {
    validate_token("Matter id", matter_id)
}

fn validate_token(label: &str, value: &str) -> Result<(), DeskError> {
    let length = value.chars().count();
    let ok = (1..=64).contains(&length)
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if ok {
        Ok(())
    } else {
        Err(DeskError::Invalid(format!(
            "{label} must be 1 to 64 letters, digits, hyphens, or underscores."
        )))
    }
}

fn validate_label(label: &str) -> Result<(), DeskError> {
    let length = label.chars().count();
    let ok = (1..=80).contains(&length)
        && label.chars().all(|ch| {
            ch.is_ascii_alphanumeric() || ch == ' ' || ch == '-' || ch == '_' || ch == '.'
        });
    if ok {
        Ok(())
    } else {
        Err(DeskError::Invalid(
            "Label must be 1 to 80 letters, digits, spaces, hyphens, underscores, or periods."
                .to_string(),
        ))
    }
}

fn validate_locator(kind: CollaborationKind, locator: &str) -> Result<(), DeskError> {
    match kind {
        CollaborationKind::LocalFolder => validate_local_folder(locator),
        CollaborationKind::SelfHostedEndpoint => validate_endpoint(locator),
        CollaborationKind::ObjectBucket => validate_bucket_locator(locator),
        CollaborationKind::FirmDrive => validate_firm_drive(locator),
    }
}

fn validate_local_folder(locator: &str) -> Result<(), DeskError> {
    if locator.is_empty()
        || locator.chars().count() > 260
        || locator.chars().any(|ch| ch.is_control())
        || locator.contains("://")
        || locator.split(['\\', '/']).any(|segment| segment == "..")
    {
        return Err(DeskError::Invalid(
            "Local folder locator must be a local path.".to_string(),
        ));
    }
    Ok(())
}

fn validate_endpoint(locator: &str) -> Result<(), DeskError> {
    let rest = if let Some(rest) = locator.strip_prefix("https://") {
        rest
    } else if let Some(rest) = locator.strip_prefix("http://") {
        rest
    } else {
        return Err(DeskError::Invalid(
            "Self-hosted endpoint must be an http or https locator without a user name."
                .to_string(),
        ));
    };
    if rest.is_empty()
        || rest.len() > 300
        || rest.contains('@')
        || rest.contains(' ')
        || rest.chars().any(|ch| ch.is_control())
    {
        return Err(DeskError::Invalid(
            "Self-hosted endpoint must be an http or https locator without a user name."
                .to_string(),
        ));
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_name = match host.rsplit_once(':') {
        Some((name, port)) => {
            if name.is_empty() || port.is_empty() || !port.chars().all(|ch| ch.is_ascii_digit()) {
                return Err(DeskError::Invalid(
                    "Self-hosted endpoint must be an http or https locator without a user name."
                        .to_string(),
                ));
            }
            name
        }
        None => host,
    };
    if host_name.is_empty() || host_name.contains("..") {
        return Err(DeskError::Invalid(
            "Self-hosted endpoint must be an http or https locator without a user name."
                .to_string(),
        ));
    }
    Ok(())
}

fn validate_bucket_locator(locator: &str) -> Result<(), DeskError> {
    let rest = locator.strip_prefix("s3://").unwrap_or(locator);
    if rest.is_empty()
        || rest.len() > 300
        || rest.contains(' ')
        || rest.contains('?')
        || rest.contains('#')
        || rest.contains('\\')
    {
        return Err(DeskError::Invalid(
            "Object bucket locator must name a bucket and an optional prefix.".to_string(),
        ));
    }
    let mut parts = rest.split('/');
    let bucket = parts.next().unwrap_or("");
    if !bucket_name_ok(bucket) {
        return Err(DeskError::Invalid(
            "Object bucket locator must name a bucket and an optional prefix.".to_string(),
        ));
    }
    for part in parts {
        if part.is_empty() || part == "." || part == ".." || !key_segment_ok(part) {
            return Err(DeskError::Invalid(
                "Object bucket locator must name a bucket and an optional prefix.".to_string(),
            ));
        }
    }
    Ok(())
}

fn bucket_name_ok(name: &str) -> bool {
    let len = name.len();
    if !(3..=63).contains(&len) {
        return false;
    }
    let bytes = name.as_bytes();
    let edges_ok = bytes[0].is_ascii_alphanumeric() && bytes[len - 1].is_ascii_alphanumeric();
    edges_ok
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-' || *byte == b'.'
        })
}

fn validate_firm_drive(locator: &str) -> Result<(), DeskError> {
    let has_name = locator
        .split(['\\', '/'])
        .any(|segment| segment.chars().any(|ch| ch.is_ascii_alphanumeric()));
    if locator.is_empty()
        || locator.len() > 300
        || locator.contains("://")
        || locator.chars().any(|ch| ch.is_control())
        || locator.split(['\\', '/']).any(|segment| segment == "..")
        || !has_name
    {
        return Err(DeskError::Invalid(
            "Firm drive locator must be a drive path.".to_string(),
        ));
    }
    Ok(())
}

fn validate_relative_key(key: &str) -> Result<(), DeskError> {
    if key.is_empty()
        || key.len() > 200
        || key.starts_with('/')
        || key.starts_with('\\')
        || key.contains('\\')
        || key.contains(':')
        || key.chars().any(|ch| ch.is_control())
    {
        return Err(DeskError::Invalid(
            "Relative key must be a relative path.".to_string(),
        ));
    }
    for segment in key.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." || !key_segment_ok(segment) {
            return Err(DeskError::Invalid(
                "Relative key must be a relative path.".to_string(),
            ));
        }
    }
    Ok(())
}

fn key_segment_ok(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.')
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeskError {
    Entitlement(String),
    Invalid(String),
    Pdf(String),
}

impl std::fmt::Display for DeskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeskError::Entitlement(message)
            | DeskError::Invalid(message)
            | DeskError::Pdf(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for DeskError {}

pub fn require_module(
    license_key: &str,
    module_id: &str,
) -> Result<licensing::ProductionDeskEntitlement, DeskError> {
    let entitlement =
        licensing::authorize_production_desk(license_key).map_err(DeskError::Entitlement)?;
    if !entitlement.allows(module_id) {
        return Err(DeskError::Entitlement(format!(
            "This key does not include {module_id}."
        )));
    }
    Ok(entitlement)
}

const OFFLINE_USAGE: &str = "\
Usage: production-desk scrub --key KEY --input FILE --output FILE [--report FILE]
production-desk stamp --key KEY --input FILE --output FILE --prefix PREFIX --start N --padding N [--suffix TEXT] [--pages FIRST-LAST] [--source NAME] [--manifest FILE]
production-desk preflight --key KEY --input FILE [--report FILE]
production-desk ocr --key KEY --input FILE --output FILE [--text PAGE:TEXT] [--report FILE]
production-desk redact --key KEY --input FILE --output FILE --cert FILE --reason TEXT --box PAGE,X,Y,WIDTH,HEIGHT [--report FILE]
production-desk loadfile validate --dat FILE [--opt FILE] [--root DIR] [--report FILE]
production-desk loadfile convert --dat FILE --format jsonl|csv --out FILE
production-desk loadfile emit --manifest FILE --volume NAME --out-dat FILE --out-opt FILE --key KEY";

/// Local commands for scrub, stamp, preflight, OCR text, redaction, and load files.
///
/// The work reads and writes the paths the caller supplies. It does not open a socket.
/// Gated commands check the Ed25519 key before they write an output file.
pub fn run_offline(args: &[String]) -> Result<(), DeskError> {
    match args.first().map(String::as_str) {
        Some("scrub") => run_scrub(args),
        Some("stamp") => run_stamp(args),
        Some("preflight") => run_preflight(args),
        Some("ocr") => run_ocr(args),
        Some("redact") => run_redact(args),
        Some("loadfile") => run_loadfile(args),
        _ => Err(DeskError::Invalid(OFFLINE_USAGE.to_string())),
    }
}

fn run_scrub(args: &[String]) -> Result<(), DeskError> {
    let scrub = parse_scrub_args(args)?;
    require_module(scrub.key, licensing::MODULE_METADATA_SCRUBBER)?;
    if let Some(report) = scrub.report {
        reject_same_path("Output", scrub.output, "report", report)?;
        reject_same_path("Input", scrub.input, "report", report)?;
    }
    let input = fs::read(scrub.input).map_err(|err| io_message("read the input file", err))?;
    let scrubbed = metadata_scrubber::scrub_pdf_bytes(&input, scrub.key)?;
    let report_body = match scrub.report {
        Some(_) => Some(json_bytes(&scrubbed.report)?),
        None => None,
    };
    let mut files = vec![(scrub.output, scrubbed.bytes.as_slice())];
    if let (Some(path), Some(body)) = (scrub.report, report_body.as_ref()) {
        files.push((path, body));
    }
    write_local_files(&files)?;
    println!("{}", scrubbed.report.summary);
    Ok(())
}

fn run_stamp(args: &[String]) -> Result<(), DeskError> {
    let flags = take_flags(args, "stamp")?;
    let key = require_single(&flags, "--key")?;
    let input = require_single(&flags, "--input")?;
    let output = require_single(&flags, "--output")?;
    let prefix = require_single(&flags, "--prefix")?;
    let start = parse_whole_number(require_single(&flags, "--start")?, "Bates start number")?;
    let padding = parse_padding(require_single(&flags, "--padding")?)?;
    let suffix = optional_single(&flags, "--suffix")?.unwrap_or("");
    let pages = optional_single(&flags, "--pages")?;
    let source = optional_single(&flags, "--source")?;
    let manifest = optional_single(&flags, "--manifest")?;
    reject_unexpected(
        &flags,
        &[
            "--key",
            "--input",
            "--output",
            "--prefix",
            "--start",
            "--padding",
            "--suffix",
            "--pages",
            "--source",
            "--manifest",
        ],
    )?;
    require_module(key, licensing::MODULE_BATES_STAMP)?;
    if let Some(manifest_path) = manifest {
        reject_same_path("Output", output, "manifest", manifest_path)?;
        reject_same_path("Input", input, "manifest", manifest_path)?;
    }
    let page_range = match pages {
        Some(value) => Some(parse_stamp_pages(value)?),
        None => None,
    };
    let source_name = match source {
        Some(value) => value.to_string(),
        None => file_label(input)?,
    };
    let bytes = fs::read(input).map_err(|err| io_message("read the input file", err))?;
    let set = bates_stamp::stamp_set(
        &[bates_stamp::StampSource {
            source_name: &source_name,
            output_path: output,
            bytes: &bytes,
            page_range,
        }],
        key,
        bates_stamp::BatesConfig {
            prefix: prefix.to_string(),
            start_number: start,
            padding,
            suffix: suffix.to_string(),
        },
    )?;
    let stamped = set.files.first().ok_or_else(|| {
        DeskError::Invalid("Production set needs at least one document.".to_string())
    })?;
    commit_local_bytes(output, &stamped.bytes, &stamped.bytes)?;
    let stored = match fs::read(output) {
        Ok(stored) => stored,
        Err(err) => {
            let _ = fs::remove_file(output);
            return Err(io_message("read the output file", err));
        }
    };
    if let Err(err) =
        bates_stamp::confirm_index_digests(&stamped.row, &bytes, &bytes, &stamped.bytes, &stored)
    {
        let _ = fs::remove_file(output);
        return Err(err);
    }
    if let Some(manifest_path) = manifest {
        if let Err(err) = write_json(manifest_path, &set.manifest) {
            let _ = fs::remove_file(output);
            let _ = fs::remove_file(manifest_path);
            return Err(err);
        }
    }
    println!(
        "Bates stamp\nInput SHA-256: {}\nOutput SHA-256: {}\nBates start: {}\nBates end: {}",
        stamped.row.input_sha256,
        stamped.row.output_sha256,
        stamped.row.bates_start,
        stamped.row.bates_end
    );
    Ok(())
}

fn run_preflight(args: &[String]) -> Result<(), DeskError> {
    let flags = take_flags(args, "preflight")?;
    let key = require_single(&flags, "--key")?;
    let input = require_single(&flags, "--input")?;
    let report = optional_single(&flags, "--report")?;
    reject_unexpected(&flags, &["--key", "--input", "--report"])?;
    let bytes = fs::read(input).map_err(|err| io_message("read the input file", err))?;
    let label = file_label(input)?;
    let inspected = preflight_ocr::inspect_pdf(&bytes, &label, key)?;
    if let Some(report_path) = report {
        write_json(report_path, &inspected)?;
    }
    println!("{}", inspected.summary);
    Ok(())
}

fn run_ocr(args: &[String]) -> Result<(), DeskError> {
    let flags = take_flags(args, "ocr")?;
    let key = require_single(&flags, "--key")?;
    let input = require_single(&flags, "--input")?;
    let output = require_single(&flags, "--output")?;
    let report = optional_single(&flags, "--report")?;
    reject_unexpected(
        &flags,
        &["--key", "--input", "--output", "--report", "--text"],
    )?;
    if let Some(report_path) = report {
        reject_same_path("Output", output, "report", report_path)?;
        reject_same_path("Input", input, "report", report_path)?;
    }
    let mut pages = Vec::new();
    for value in repeat_values(&flags, "--text") {
        pages.push(parse_page_text(value)?);
    }
    let bytes = fs::read(input).map_err(|err| io_message("read the input file", err))?;
    let recognized = preflight_ocr::apply_local_ocr(&bytes, key, &pages)?;
    let report_body = match report {
        Some(_) => Some(json_bytes(&recognized.result)?),
        None => None,
    };
    let mut files = vec![(output, recognized.bytes.as_slice())];
    if let (Some(path), Some(body)) = (report, report_body.as_ref()) {
        files.push((path, body));
    }
    write_local_files(&files)?;
    println!("{}", recognized.result.detail);
    Ok(())
}

fn run_loadfile(args: &[String]) -> Result<(), DeskError> {
    match args.get(1).map(String::as_str) {
        Some("validate") => run_loadfile_validate(args),
        Some("convert") => run_loadfile_convert(args),
        Some("emit") => run_loadfile_emit(args),
        _ => Err(DeskError::Invalid(OFFLINE_USAGE.to_string())),
    }
}

fn run_loadfile_validate(args: &[String]) -> Result<(), DeskError> {
    let flags = take_loadfile_flags(args, "validate")?;
    let dat_path = require_single(&flags, "--dat")?;
    let opt_path = optional_single(&flags, "--opt")?;
    let root = optional_single(&flags, "--root")?;
    let report_path = optional_single(&flags, "--report")?;
    reject_unexpected(&flags, &["--dat", "--opt", "--root", "--report"])?;
    let dat = load_file::read_dat(dat_path)?;
    let opt = match opt_path {
        Some(path) => Some(load_file::read_opt(path)?),
        None => None,
    };
    let report = load_file::validate_load_files(&dat, opt.as_ref(), root.map(Path::new));
    if let Some(path) = report_path {
        write_json(path, &report)?;
    }
    if report.ok {
        println!(
            "Load file validation passed. DAT rows: {}. OPT rows: {}.",
            report.dat_rows, report.opt_rows
        );
        Ok(())
    } else {
        println!(
            "Load file validation found {} issue(s). DAT rows: {}. OPT rows: {}.",
            report.issues.len(),
            report.dat_rows,
            report.opt_rows
        );
        Err(DeskError::Invalid(format!(
            "Load file validation found {} issue(s).",
            report.issues.len()
        )))
    }
}

fn run_loadfile_convert(args: &[String]) -> Result<(), DeskError> {
    let flags = take_loadfile_flags(args, "convert")?;
    let dat_path = require_single(&flags, "--dat")?;
    let format = require_single(&flags, "--format")?;
    let out_path = require_single(&flags, "--out")?;
    reject_unexpected(&flags, &["--dat", "--format", "--out"])?;
    reject_same_path("DAT", dat_path, "output", out_path)?;
    let dat = load_file::read_dat(dat_path)?;
    let bytes = match format {
        "jsonl" => load_file::to_jsonl(&dat)?,
        "csv" => load_file::to_rfc4180_csv(&dat)?,
        _ => {
            return Err(DeskError::Invalid(
                "Format must be jsonl or csv.".to_string(),
            ))
        }
    };
    load_file::write_converted(out_path, &bytes)?;
    println!("Wrote {format} output.");
    Ok(())
}

fn run_loadfile_emit(args: &[String]) -> Result<(), DeskError> {
    let flags = take_loadfile_flags(args, "emit")?;
    let manifest_path = require_single(&flags, "--manifest")?;
    let volume = require_single(&flags, "--volume")?;
    let out_dat = require_single(&flags, "--out-dat")?;
    let out_opt = require_single(&flags, "--out-opt")?;
    let key = require_single(&flags, "--key")?;
    reject_unexpected(
        &flags,
        &["--manifest", "--volume", "--out-dat", "--out-opt", "--key"],
    )?;
    require_module(key, licensing::MODULE_LOAD_FILE)?;
    reject_same_path("DAT output", out_dat, "OPT output", out_opt)?;
    reject_same_path("Manifest", manifest_path, "DAT output", out_dat)?;
    reject_same_path("Manifest", manifest_path, "OPT output", out_opt)?;
    let manifest_text = fs::read_to_string(manifest_path)
        .map_err(|err| io_message("read the manifest file", err))?;
    let manifest: bates_stamp::ProductionManifest = serde_json::from_str(&manifest_text)
        .map_err(|err| DeskError::Invalid(format!("Could not read the manifest: {err}")))?;
    let emitted = load_file::emit_from_manifest(&manifest, volume, key)?;
    write_local_files(&[
        (out_dat, emitted.dat_bytes.as_slice()),
        (out_opt, emitted.opt_bytes.as_slice()),
    ])?;
    println!("Wrote Concordance DAT and Opticon OPT files.");
    Ok(())
}

fn take_loadfile_flags<'a>(args: &'a [String], command: &str) -> Result<FlagSet<'a>, DeskError> {
    if args.first().map(String::as_str) != Some("loadfile")
        || args.get(1).map(String::as_str) != Some(command)
    {
        return Err(DeskError::Invalid(OFFLINE_USAGE.to_string()));
    }
    let mut singles = Vec::new();
    let mut index = 2;
    while index < args.len() {
        let flag = args[index].as_str();
        let Some(value) = args.get(index + 1).filter(|value| !value.starts_with("--")) else {
            return Err(DeskError::Invalid(format!("Missing value for {flag}.")));
        };
        match flag {
            "--dat" | "--opt" | "--root" | "--report" | "--format" | "--out" | "--manifest"
            | "--volume" | "--out-dat" | "--out-opt" | "--key" => {
                singles.push((flag, value.as_str()));
            }
            _ => return Err(DeskError::Invalid(format!("Unknown argument {flag}."))),
        }
        index += 2;
    }
    Ok(FlagSet {
        singles,
        repeats: Vec::new(),
    })
}

fn run_redact(args: &[String]) -> Result<(), DeskError> {
    let flags = take_flags(args, "redact")?;
    let key = require_single(&flags, "--key")?;
    let input = require_single(&flags, "--input")?;
    let output = require_single(&flags, "--output")?;
    let cert = require_single(&flags, "--cert")?;
    let reason = require_single(&flags, "--reason")?;
    let report = optional_single(&flags, "--report")?;
    reject_unexpected(
        &flags,
        &[
            "--key", "--input", "--output", "--cert", "--reason", "--report", "--box",
        ],
    )?;
    let mut boxes = Vec::new();
    for value in repeat_values(&flags, "--box") {
        boxes.push(parse_box(value)?);
    }
    if boxes.is_empty() {
        return Err(DeskError::Invalid("Missing --box.".to_string()));
    }
    reject_same_path("Output", output, "certificate", cert)?;
    reject_same_path("Input", input, "certificate", cert)?;
    if let Some(report_path) = report {
        reject_same_path("Output", output, "report", report_path)?;
        reject_same_path("Input", input, "report", report_path)?;
        reject_same_path("Certificate", cert, "report", report_path)?;
    }
    let bytes = fs::read(input).map_err(|err| io_message("read the input file", err))?;
    let redacted = redaction_cert::redact_pdf_bytes(
        &bytes,
        key,
        redaction_cert::RedactionSpec {
            boxes,
            reason: reason.to_string(),
        },
    )?;
    let certificate = redaction_cert::certificate_pdf(&redacted.attestation)?;
    let report_body = match report {
        Some(_) => Some(json_bytes(&redacted.attestation)?),
        None => None,
    };
    let mut files = vec![(output, redacted.bytes.as_slice()), (cert, certificate.as_slice())];
    if let (Some(path), Some(body)) = (report, report_body.as_ref()) {
        files.push((path, body));
    }
    write_local_files(&files)?;
    let stored_pdf = match fs::read(output) {
        Ok(stored) => stored,
        Err(err) => {
            remove_paths(&files);
            return Err(io_message("read the output file", err));
        }
    };
    let stored_cert = match fs::read(cert) {
        Ok(stored) => stored,
        Err(err) => {
            remove_paths(&files);
            return Err(io_message("read the output file", err));
        }
    };
    match redaction_cert::verify_certificate_pdf(&stored_cert, &stored_pdf) {
        Ok(result) if result.detail == "Signature matches." => {}
        Ok(result) => {
            remove_paths(&files);
            return Err(DeskError::Invalid(result.detail));
        }
        Err(err) => {
            remove_paths(&files);
            return Err(err);
        }
    }
    println!(
        "Redaction certificate\nInput SHA-256: {}\nOutput SHA-256: {}\nSignature: {}",
        redacted.attestation.payload.input_sha256,
        redacted.attestation.payload.output_sha256,
        redacted.attestation.signature_hex
    );
    Ok(())
}

struct FlagSet<'a> {
    singles: Vec<(&'a str, &'a str)>,
    repeats: Vec<(&'a str, &'a str)>,
}

fn take_flags<'a>(args: &'a [String], command: &str) -> Result<FlagSet<'a>, DeskError> {
    if args.first().map(String::as_str) != Some(command) {
        return Err(DeskError::Invalid(OFFLINE_USAGE.to_string()));
    }
    let mut singles = Vec::new();
    let mut repeats = Vec::new();
    let mut index = 1;
    while index < args.len() {
        let flag = args[index].as_str();
        let Some(value) = args.get(index + 1).filter(|value| !value.starts_with("--")) else {
            return Err(DeskError::Invalid(format!("Missing value for {flag}.")));
        };
        match flag {
            "--box" | "--text" => repeats.push((flag, value.as_str())),
            "--key" | "--input" | "--output" | "--report" | "--cert" | "--reason" | "--prefix"
            | "--start" | "--padding" | "--suffix" | "--pages" | "--source" | "--manifest" => {
                singles.push((flag, value.as_str()));
            }
            _ => return Err(DeskError::Invalid(format!("Unknown argument {flag}."))),
        }
        index += 2;
    }
    Ok(FlagSet { singles, repeats })
}

fn require_single<'a>(flags: &FlagSet<'a>, name: &str) -> Result<&'a str, DeskError> {
    optional_single(flags, name)?.ok_or_else(|| DeskError::Invalid(format!("Missing {name}.")))
}

fn optional_single<'a>(flags: &FlagSet<'a>, name: &str) -> Result<Option<&'a str>, DeskError> {
    let mut found = None;
    for (flag, value) in &flags.singles {
        if *flag == name {
            if found.is_some() {
                return Err(DeskError::Invalid(format!("Duplicate {name}.")));
            }
            found = Some(*value);
        }
    }
    Ok(found)
}

fn repeat_values<'a>(flags: &FlagSet<'a>, name: &str) -> Vec<&'a str> {
    flags
        .repeats
        .iter()
        .filter(|(flag, _)| *flag == name)
        .map(|(_, value)| *value)
        .collect()
}

fn reject_unexpected(flags: &FlagSet<'_>, allowed: &[&str]) -> Result<(), DeskError> {
    for (flag, _) in flags.singles.iter().chain(flags.repeats.iter()) {
        if !allowed.contains(flag) {
            return Err(DeskError::Invalid(format!("Unknown argument {flag}.")));
        }
    }
    Ok(())
}

fn file_label(path: &str) -> Result<String, DeskError> {
    let name = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if name.trim().is_empty() {
        return Err(DeskError::Invalid(
            "Document label must be 1 to 256 characters.".to_string(),
        ));
    }
    Ok(name.to_string())
}

fn parse_page_text(value: &str) -> Result<preflight_ocr::PageText, DeskError> {
    let Some((page, text)) = value.split_once(':') else {
        return Err(DeskError::Invalid(
            "OCR text must be page:text.".to_string(),
        ));
    };
    let page = page
        .parse::<u32>()
        .map_err(|_| DeskError::Invalid("OCR text must be page:text.".to_string()))?;
    Ok(preflight_ocr::PageText {
        page,
        text: text.to_string(),
    })
}

fn parse_box(value: &str) -> Result<redaction_cert::RedactionBox, DeskError> {
    let parts: Vec<&str> = value.split(',').collect();
    if parts.len() != 5 {
        return Err(DeskError::Invalid(
            "Redaction box must be page,x,y,width,height.".to_string(),
        ));
    }
    let page = parts[0].parse::<u32>().map_err(|_| box_parse_error())?;
    let x = parts[1].parse::<f32>().map_err(|_| box_parse_error())?;
    let y = parts[2].parse::<f32>().map_err(|_| box_parse_error())?;
    let width = parts[3].parse::<f32>().map_err(|_| box_parse_error())?;
    let height = parts[4].parse::<f32>().map_err(|_| box_parse_error())?;
    Ok(redaction_cert::RedactionBox {
        page,
        x,
        y,
        width,
        height,
    })
}

fn box_parse_error() -> DeskError {
    DeskError::Invalid("Redaction box must be page,x,y,width,height.".to_string())
}

fn write_bytes(path: &str, bytes: &[u8]) -> Result<(), DeskError> {
    commit_local_bytes(path, bytes, bytes)
}

fn write_local_files(files: &[(&str, &[u8])]) -> Result<(), DeskError> {
    let mut written = Vec::new();
    for (path, bytes) in files {
        if let Err(err) = write_bytes(path, bytes) {
            remove_written(&written);
            return Err(err);
        }
        written.push((*path).to_string());
    }
    Ok(())
}

fn remove_paths(files: &[(&str, &[u8])]) {
    for (path, _) in files.iter().rev() {
        let _ = fs::remove_file(path);
    }
}

fn remove_written(paths: &[String]) {
    for path in paths.iter().rev() {
        let _ = fs::remove_file(path);
    }
}

fn reject_same_path(
    left_label: &str,
    left_path: &str,
    right_label: &str,
    right_path: &str,
) -> Result<(), DeskError> {
    if paths_match(left_path, right_path) {
        Err(DeskError::Invalid(format!(
            "{left_label} and {right_label} must be different files."
        )))
    } else {
        Ok(())
    }
}

fn paths_match(left: &str, right: &str) -> bool {
    path_key(left) == path_key(right)
}

fn path_key(path: &str) -> String {
    let mut parts = Vec::new();
    for segment in path.split(['\\', '/']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        parts.push(segment.to_ascii_lowercase());
    }
    parts.join("/")
}

/// Hash `bytes`, require `read_back` to have the same length, then write the file.
///
/// A length mismatch returns before any output file is created.
pub fn commit_local_bytes(path: &str, bytes: &[u8], read_back: &[u8]) -> Result<(), DeskError> {
    let digest = pdf_engine::hash_bytes_with_read_back(bytes, read_back).map_err(DeskError::Pdf)?;
    let destination = Path::new(path);
    if let Some(parent) = destination.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|err| io_message("create the output folder", err))?;
        }
    }
    let temp_path = format!("{path}.part");
    let temp = Path::new(&temp_path);
    if let Err(err) = fs::write(temp, bytes) {
        return Err(io_message("write the output file", err));
    }
    let stored = match fs::read(temp) {
        Ok(stored) => stored,
        Err(err) => {
            let _ = fs::remove_file(temp);
            return Err(io_message("read the output file", err));
        }
    };
    if stored.len() as u64 != digest.byte_count
        || pdf_engine::sha256_hex(&stored) != digest.sha256_hex
    {
        let _ = fs::remove_file(temp);
        return Err(DeskError::Pdf(format!(
            "Hashed byte count {}. Read-back byte count {}.",
            digest.byte_count,
            stored.len()
        )));
    }
    if destination.exists() {
        if let Err(err) = fs::remove_file(destination) {
            let _ = fs::remove_file(temp);
            return Err(io_message("replace the output file", err));
        }
    }
    if let Err(err) = fs::rename(temp, destination) {
        let _ = fs::remove_file(temp);
        return Err(io_message("write the output file", err));
    }
    let final_bytes = match fs::read(destination) {
        Ok(stored) => stored,
        Err(err) => {
            let _ = fs::remove_file(destination);
            return Err(io_message("read the output file", err));
        }
    };
    if final_bytes.len() as u64 != digest.byte_count
        || pdf_engine::sha256_hex(&final_bytes) != digest.sha256_hex
    {
        let _ = fs::remove_file(destination);
        return Err(DeskError::Pdf(format!(
            "Hashed byte count {}. Read-back byte count {}.",
            digest.byte_count,
            final_bytes.len()
        )));
    }
    Ok(())
}

pub(crate) fn checked_sha256(bytes: &[u8]) -> Result<String, DeskError> {
    checked_sha256_read_back(bytes, bytes)
}

pub(crate) fn checked_sha256_read_back(
    bytes: &[u8],
    read_back: &[u8],
) -> Result<String, DeskError> {
    let digest = pdf_engine::hash_bytes_with_read_back(bytes, read_back).map_err(DeskError::Pdf)?;
    Ok(digest.sha256_hex)
}

fn write_json<T: serde::Serialize>(path: &str, value: &T) -> Result<(), DeskError> {
    write_bytes(path, &json_bytes(value)?)
}

fn json_bytes<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, DeskError> {
    let body = serde_json::to_string_pretty(value)
        .map_err(|err| DeskError::Pdf(format!("Could not encode the report: {err}")))?;
    Ok(format!("{body}\n").into_bytes())
}

struct ScrubArgs<'a> {
    key: &'a str,
    input: &'a str,
    output: &'a str,
    report: Option<&'a str>,
}

fn parse_scrub_args(args: &[String]) -> Result<ScrubArgs<'_>, DeskError> {
    if args.first().map(String::as_str) != Some("scrub") {
        return Err(DeskError::Invalid(
            "Usage: production-desk scrub --key KEY --input FILE --output FILE [--report FILE]"
                .to_string(),
        ));
    }

    let mut key = None;
    let mut input = None;
    let mut output = None;
    let mut report = None;
    let mut index = 1;
    while index < args.len() {
        let flag = args[index].as_str();
        let Some(value) = args.get(index + 1).filter(|value| !value.starts_with("--")) else {
            return Err(DeskError::Invalid(format!("Missing value for {flag}.")));
        };
        match flag {
            "--key" => assign_once(&mut key, "--key", value.as_str())?,
            "--input" => assign_once(&mut input, "--input", value.as_str())?,
            "--output" => assign_once(&mut output, "--output", value.as_str())?,
            "--report" => assign_once(&mut report, "--report", value.as_str())?,
            _ => return Err(DeskError::Invalid(format!("Unknown argument {flag}."))),
        }
        index += 2;
    }

    Ok(ScrubArgs {
        key: key.ok_or_else(|| DeskError::Invalid("Missing --key.".to_string()))?,
        input: input.ok_or_else(|| DeskError::Invalid("Missing --input.".to_string()))?,
        output: output.ok_or_else(|| DeskError::Invalid("Missing --output.".to_string()))?,
        report,
    })
}

fn assign_once<'a>(
    slot: &mut Option<&'a str>,
    flag: &str,
    value: &'a str,
) -> Result<(), DeskError> {
    if slot.is_some() {
        return Err(DeskError::Invalid(format!("Duplicate {flag}.")));
    }
    *slot = Some(value);
    Ok(())
}

fn parse_whole_number(value: &str, label: &str) -> Result<u32, DeskError> {
    value
        .parse::<u32>()
        .map_err(|_| DeskError::Invalid(format!("{label} must be a whole number.")))
}

fn parse_padding(value: &str) -> Result<u8, DeskError> {
    value
        .parse::<u8>()
        .map_err(|_| DeskError::Invalid("Bates padding must be a whole number.".to_string()))
}

fn parse_stamp_pages(value: &str) -> Result<bates_stamp::PageRange, DeskError> {
    let Some((first, last)) = value.split_once('-') else {
        return Err(DeskError::Invalid(
            "Page range must be FIRST-LAST.".to_string(),
        ));
    };
    let first = first
        .parse::<u32>()
        .map_err(|_| DeskError::Invalid("Page range must be FIRST-LAST.".to_string()))?;
    let last = last
        .parse::<u32>()
        .map_err(|_| DeskError::Invalid("Page range must be FIRST-LAST.".to_string()))?;
    bates_stamp::PageRange::new(first, last)
}

fn io_message(action: &str, err: std::io::Error) -> DeskError {
    DeskError::Pdf(format!("Could not {action}: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_key_does_not_create_output() {
        let output =
            std::env::temp_dir().join(format!("ap-desk-no-write-{}.pdf", std::process::id()));
        let _ = fs::remove_file(&output);
        let err = run_offline(&[
            "scrub".to_string(),
            "--key".to_string(),
            "not-a-key".to_string(),
            "--input".to_string(),
            "missing.pdf".to_string(),
            "--output".to_string(),
            output.display().to_string(),
        ])
        .unwrap_err();
        assert_eq!(err.to_string(), "License key is not valid.");
        assert!(!output.exists());
    }

    #[test]
    fn scrub_usage_requires_key_input_and_output() {
        let err = run_offline(&["catalog".to_string()]).unwrap_err();
        assert!(err.to_string().contains("production-desk scrub"));
        assert!(err.to_string().contains("production-desk stamp"));
        let err = run_offline(&[
            "scrub".to_string(),
            "--input".to_string(),
            "in.pdf".to_string(),
            "--output".to_string(),
            "out.pdf".to_string(),
        ])
        .unwrap_err();
        assert_eq!(err.to_string(), "Missing --key.");
    }

    #[test]
    fn read_back_mismatch_does_not_create_a_file() {
        let dir = std::env::temp_dir().join(format!("ap-desk-commit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        let output = dir.join("out.pdf");
        let output_text = output.display().to_string();
        let err =
            commit_local_bytes(&output_text, b"0123456789abcdef", b"0123456789abcde").unwrap_err();
        assert_eq!(
            err.to_string(),
            "Hashed byte count 16. Read-back byte count 15."
        );
        assert!(!output.exists());
        assert!(!dir.join("out.pdf.part").exists());

        commit_local_bytes(&output_text, b"0123456789abcdef", b"0123456789abcdef").expect("write");
        let stored = fs::read(&output).expect("stored");
        assert_eq!(stored, b"0123456789abcdef");
        crate::pdf_engine::confirm_read_back_count(16, stored.len() as u64).expect("count");
        let _ = fs::remove_dir_all(&dir);

        let stamp_out =
            std::env::temp_dir().join(format!("ap-desk-stamp-key-{}.pdf", std::process::id()));
        let _ = fs::remove_file(&stamp_out);
        let err = run_offline(&[
            "stamp".to_string(),
            "--key".to_string(),
            "not-a-key".to_string(),
            "--input".to_string(),
            "missing.pdf".to_string(),
            "--output".to_string(),
            stamp_out.display().to_string(),
            "--prefix".to_string(),
            "ACME".to_string(),
            "--start".to_string(),
            "1".to_string(),
            "--padding".to_string(),
            "4".to_string(),
        ])
        .unwrap_err();
        assert_eq!(err.to_string(), "License key is not valid.");
        assert!(!stamp_out.exists());
    }

    #[test]
    fn duplicate_flags_and_same_paths_do_not_write() {
        let err = run_offline(&[
            "scrub".to_string(),
            "--key".to_string(),
            "one".to_string(),
            "--key".to_string(),
            "two".to_string(),
            "--input".to_string(),
            "in.pdf".to_string(),
            "--output".to_string(),
            "out.pdf".to_string(),
        ])
        .unwrap_err();
        assert_eq!(err.to_string(), "Duplicate --key.");

        let output = std::env::temp_dir().join(format!(
            "ap-desk-same-path-{}.pdf",
            std::process::id()
        ));
        let _ = fs::remove_file(&output);
        let err = run_offline(&[
            "redact".to_string(),
            "--key".to_string(),
            crate::licensing::EVAL_KEY_UNEXPIRED.to_string(),
            "--input".to_string(),
            "missing.pdf".to_string(),
            "--output".to_string(),
            output.display().to_string(),
            "--cert".to_string(),
            output.display().to_string(),
            "--reason".to_string(),
            "Account number".to_string(),
            "--box".to_string(),
            "1,1,1,2,2".to_string(),
        ])
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Output and certificate must be different files."
        );
        assert!(!output.exists());
    }

    #[test]
    fn mode_and_audit_records_stay_local() {
        let sha_in = "ab".repeat(32);
        let sha_out = "cd".repeat(32);
        let strict = make_audit_entry(
            "ada-01",
            ActorRole::Paralegal,
            "ACME-100",
            &sha_in,
            &sha_out,
            ProcessingMode::StrictLocalZeroEgress,
        )
        .expect("strict audit");
        let shared = make_audit_entry(
            "ben-02",
            ActorRole::Reviewer,
            "ACME-100",
            &sha_in,
            &sha_out,
            ProcessingMode::ConvenienceShared,
        )
        .expect("shared audit");
        assert_eq!(strict.mode, ProcessingMode::StrictLocalZeroEgress);
        assert_eq!(shared.mode, ProcessingMode::ConvenienceShared);
        assert_ne!(strict, shared);

        let mut entries = vec![shared.clone(), strict.clone()];
        order_audit_entries(&mut entries);
        assert_eq!(entries, vec![strict.clone(), shared.clone()]);
        order_audit_entries(&mut entries);
        assert_eq!(entries[0], strict);

        let encoded = serde_json::to_string(&strict).unwrap();
        assert!(encoded.contains("strict_local_zero_egress"));
        assert!(encoded.contains("paralegal"));
        let decoded: AuditEntry = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, strict);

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
            Some(local.clone()),
        )
        .expect("strict mode");
        assert_eq!(
            strict_mode.sync.unwrap().target.locator,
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
        assert_eq!(bucket.target.locator, "s3://acme-docs/matters/vol1");
        assert_eq!(endpoint.target.locator, "https://desk.example:8443/v1");
        assert_eq!(drive.target.locator, r"\\files\Matters\ACME-100");

        let convenience = record_mode(
            ProcessingMode::ConvenienceShared,
            "ACME-100",
            Some(bucket.clone()),
        )
        .expect("convenience");
        assert_eq!(convenience.mode, ProcessingMode::ConvenienceShared);
        assert_eq!(
            convenience.sync.unwrap().target.kind,
            CollaborationKind::ObjectBucket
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

        assert_eq!(
            make_audit_entry(
                "ada 01",
                ActorRole::Attorney,
                "ACME-100",
                &sha_in,
                &sha_out,
                ProcessingMode::StrictLocalZeroEgress,
            )
            .unwrap_err()
            .to_string(),
            "Actor id must be 1 to 64 letters, digits, hyphens, or underscores."
        );
        assert_eq!(
            companion_sync_ref(
                CollaborationKind::LocalFolder,
                "Chambers folder",
                r"C:\Matters\ACME-100",
                "ACME-100",
                "../letter.pdf",
            )
            .unwrap_err()
            .to_string(),
            "Relative key must be a relative path."
        );
        assert_eq!(
            record_mode(ProcessingMode::ConvenienceShared, "ACME-100", None)
                .expect("no sync")
                .sync,
            None
        );
    }

    #[test]
    fn read_back_mismatch_and_ed25519_checks_stay_on_the_desk() {
        use std::io::Cursor;

        let sample = b"desk-local-bytes";
        let mismatch = crate::pdf_engine::hash_reader_with_read_back(
            Cursor::new(&sample[..]),
            Cursor::new(&sample[..15]),
        )
        .unwrap_err();
        assert_eq!(mismatch, "Hashed byte count 16. Read-back byte count 15.");
        assert_eq!(
            crate::pdf_engine::confirm_read_back_count(16, 15).unwrap_err(),
            "Hashed byte count 16. Read-back byte count 15."
        );
        let matched = crate::pdf_engine::hash_reader_with_read_back(
            Cursor::new(&sample[..]),
            Cursor::new(&sample[..]),
        )
        .unwrap();
        assert_eq!(matched.byte_count, 16);
        assert_eq!(matched.sha256_hex, crate::pdf_engine::sha256_hex(sample));

        let mut tampered = crate::licensing::EVAL_KEY_UNEXPIRED.to_string();
        tampered.replace_range(10..11, "A");
        for module_id in crate::licensing::PRODUCTION_DESK_MODULE_IDS {
            assert_eq!(
                require_module(&tampered, module_id)
                    .unwrap_err()
                    .to_string(),
                "License key is not valid."
            );
            assert_eq!(
                require_module(crate::licensing::EVAL_KEY_EXPIRED, module_id)
                    .unwrap_err()
                    .to_string(),
                "License key expired."
            );
            let grant = require_module(crate::licensing::EVAL_KEY_UNEXPIRED, module_id)
                .expect("offline grant");
            assert_eq!(grant.claims.seat, "ALPHA-01");
            assert_eq!(grant.claims.key_type, "trial");
            assert!(grant.allows(module_id));
        }
    }
}
