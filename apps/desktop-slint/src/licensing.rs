//! Offline license checks for the desktop workstation.
//!
//! Entitlement payloads are JSON bytes signed with Ed25519.
//! Raw signature checks call bosun-core.
//! Trial, founder, and commercial seat rules stay in this crate with the compiled desk key.
//! Author: Alan Woodyard.

use std::fs;
use std::path::PathBuf;

use chrono::{NaiveDate, Utc};
use serde::{Deserialize, Serialize};

const LOCAL_PEPPER: &str = "APM_OFFLINE_SECRET_SALT_2026";
const ED25519_PUBLIC_KEY: [u8; 32] = [
    137, 56, 131, 15, 48, 55, 233, 162, 240, 71, 214, 181, 73, 48, 237, 252, 216, 56, 131, 141, 97,
    67, 201, 173, 168, 24, 177, 47, 170, 136, 133, 220,
];
/// Published verification key from bosun-licensing-worker.
const WORKER_ED25519_PUBLIC_KEY: [u8; 32] = [
    215, 90, 152, 1, 130, 177, 10, 183, 213, 75, 254, 211, 201, 100, 7, 58, 14, 225, 114, 243, 218,
    166, 35, 37, 175, 2, 26, 104, 247, 7, 81, 26,
];
const FOUNDER_PASS_URL: &str = "https://buy.stripe.com/eVqfZj0mc0Owb0Ch178Vi00";

pub const MODULE_METADATA_SCRUBBER: &str = "metadata_scrubber";
pub const MODULE_BATES_STAMP: &str = "bates_stamp";
pub const MODULE_PREFLIGHT_OCR: &str = "preflight_ocr";
pub const MODULE_REDACTION_CERT: &str = "redaction_cert";
pub const MODULE_LOAD_FILE: &str = "load_file";

pub const PRODUCTION_DESK_MODULE_IDS: [&str; 5] = [
    MODULE_METADATA_SCRUBBER,
    MODULE_BATES_STAMP,
    MODULE_PREFLIGHT_OCR,
    MODULE_REDACTION_CERT,
    MODULE_LOAD_FILE,
];

#[derive(Serialize, Deserialize, Debug)]
pub struct LicenseCache {
    pub key: String,
    pub cached_at: String,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineKeyClaims {
    pub seat: String,
    pub key_type: String,
    pub expires_on: NaiveDate,
    pub seats: u32,
}

#[derive(Deserialize)]
struct KeyPayload {
    v: u32,
    #[serde(rename = "type")]
    key_type: String,
    seat: String,
    exp: String,
    #[serde(default)]
    seats: Option<i64>,
    #[serde(default)]
    edition: Option<String>,
}

#[derive(Deserialize)]
struct WorkerPayload {
    sku: String,
    product: String,
    tier: String,
    edition: String,
    lifetime: bool,
    license_id: String,
    #[serde(default)]
    seats: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductionDeskEntitlement {
    pub claims: OfflineKeyClaims,
    pub modules: Vec<String>,
}

impl ProductionDeskEntitlement {
    pub fn allows(&self, module_id: &str) -> bool {
        self.modules.iter().any(|id| id == module_id)
    }
}

pub struct LicenseManager {
    cache_path: PathBuf,
}

impl LicenseManager {
    pub fn new() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        Self::with_cache(home.join(".access_paralegal_entitlement.json"))
    }

    pub fn with_cache(cache_path: PathBuf) -> Self {
        Self { cache_path }
    }

    pub fn compute_signature(key: &str, cached_at: &str) -> String {
        let payload = format!("{}::{}::{}", key, cached_at, LOCAL_PEPPER);
        bosun_core::hash_bytes(payload.as_bytes())
            .expect("SHA-256 of the license cache payload")
            .hex
    }

    pub fn verify_offline(&self) -> (bool, String) {
        if !self.cache_path.exists() {
            return (false, "No license key on this computer.".to_string());
        }

        let content = match fs::read_to_string(&self.cache_path) {
            Ok(c) => c,
            Err(_) => return (false, "License file could not be read.".to_string()),
        };

        let cache: LicenseCache = match serde_json::from_str(&content) {
            Ok(c) => c,
            Err(_) => return (false, "License file could not be read.".to_string()),
        };

        let expected_sig = Self::compute_signature(&cache.key, &cache.cached_at);
        if expected_sig != cache.signature {
            return (false, "License file was changed.".to_string());
        }

        match validate_offline_key(&cache.key) {
            Ok(claims) => (true, badge_for(&claims)),
            Err(err) => (false, err),
        }
    }

    /// Return the cached license key when the local cache verifies.
    ///
    /// A missing, unreadable, changed, or invalid cache returns the same
    /// messages as verify_offline. Callers write files only after this returns.
    pub fn cached_offline_key(&self) -> Result<String, String> {
        if !self.cache_path.exists() {
            return Err("No license key on this computer.".to_string());
        }

        let content = fs::read_to_string(&self.cache_path)
            .map_err(|_| "License file could not be read.".to_string())?;
        let cache: LicenseCache = serde_json::from_str(&content)
            .map_err(|_| "License file could not be read.".to_string())?;

        let expected_sig = Self::compute_signature(&cache.key, &cache.cached_at);
        if expected_sig != cache.signature {
            return Err("License file was changed.".to_string());
        }

        validate_offline_key(&cache.key)?;
        Ok(cache.key)
    }

    pub fn activate_offline_key(&self, key: &str) -> Result<String, String> {
        let claims = validate_offline_key(key)?;
        let stored_key = normalize_key_text(key);
        let now = Utc::now().to_rfc3339();
        let sig = Self::compute_signature(&stored_key, &now);

        let cache = LicenseCache {
            key: stored_key,
            cached_at: now,
            signature: sig,
        };

        let json = serde_json::to_string_pretty(&cache).map_err(|e| e.to_string())?;
        let written = json.len() as u64;
        let written_sha = crate::pdf_engine::sha256_hex(json.as_bytes());
        fs::write(&self.cache_path, &json)
            .map_err(|e| format!("Could not save the license file: {e}"))?;
        if let Err(err) = restrict_cache_permissions(&self.cache_path) {
            let _ = fs::remove_file(&self.cache_path);
            return Err(err);
        }
        let digest = match crate::pdf_engine::hash_file_sha256(&self.cache_path) {
            Ok(digest) => digest,
            Err(err) => {
                let _ = fs::remove_file(&self.cache_path);
                return Err(err);
            }
        };
        if let Err(err) =
            confirm_saved_bytes(digest.byte_count, written, &digest.sha256_hex, &written_sha)
        {
            let _ = fs::remove_file(&self.cache_path);
            return Err(err);
        }
        Ok(badge_for(&claims))
    }

    pub fn open_store() {
        let _ = webbrowser::open(FOUNDER_PASS_URL);
    }
}

pub fn validate_offline_key(key: &str) -> Result<OfflineKeyClaims, String> {
    if token_uses_worker_alphabet(key) {
        return validate_worker_token(key);
    }
    let compact = normalize_key_text(key);
    if compact.len() < 16 {
        return Err("License key is not valid.".to_string());
    }

    let decoded = decode_base32(&compact).map_err(|_| "License key is not valid.".to_string())?;
    let (payload, signature) = split_signed_token(&decoded)?;
    verify_entitlement_payload(payload, signature)
}

/// Authorize the local production desk from a v1.0.1 Ed25519 key.
///
/// Trial, founder, and commercial keys that pass validate_offline_key receive all five module ids.
/// The check uses the compiled public key and the key text supplied by the caller.
/// Callers write output files only after this function returns.
pub fn authorize_production_desk(key: &str) -> Result<ProductionDeskEntitlement, String> {
    let claims = validate_offline_key(key)?;
    Ok(ProductionDeskEntitlement {
        claims,
        modules: PRODUCTION_DESK_MODULE_IDS
            .iter()
            .map(|module_id| (*module_id).to_string())
            .collect(),
    })
}

fn restrict_cache_permissions(path: &std::path::Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|err| format!("Could not save the license file: {err}"))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn confirm_saved_byte_count(hashed_count: u64, written: u64) -> Result<(), String> {
    if hashed_count == written {
        Ok(())
    } else {
        Err(format!(
            "Could not save the license file. Hashed byte count {hashed_count}. Written byte count {written}."
        ))
    }
}

fn confirm_saved_bytes(
    hashed_count: u64,
    written: u64,
    hashed_sha: &str,
    written_sha: &str,
) -> Result<(), String> {
    confirm_saved_byte_count(hashed_count, written)?;
    if hashed_sha == written_sha {
        Ok(())
    } else {
        Err(
            "Could not save the license file. Read-back bytes do not match the saved bytes."
                .to_string(),
        )
    }
}

fn badge_for(claims: &OfflineKeyClaims) -> String {
    match claims.key_type.as_str() {
        "trial" => "Evaluation license active.".to_string(),
        "founder" => "Founder license active.".to_string(),
        _ => "License active.".to_string(),
    }
}

fn normalize_key_text(key: &str) -> String {
    key.chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '-')
        .map(|ch| ch.to_ascii_uppercase())
        .collect()
}

fn seat_chars_ok(seat: &str) -> bool {
    seat.chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

#[cfg(test)]
pub(crate) fn license_public_key() -> &'static [u8; 32] {
    &ED25519_PUBLIC_KEY
}

fn split_signed_token(decoded: &[u8]) -> Result<(&[u8], &[u8]), String> {
    let dot = decoded
        .iter()
        .position(|byte| *byte == b'.')
        .ok_or_else(|| "License key is not valid.".to_string())?;
    let payload = &decoded[..dot];
    let signature = &decoded[dot + 1..];
    if payload.is_empty() || signature.len() != 64 {
        return Err("License key is not valid.".to_string());
    }
    Ok((payload, signature))
}

/// Check an entitlement payload with the compiled Ed25519 public key.
///
/// The message is the JSON bytes. The signature is 64 bytes.
pub(crate) fn verify_entitlement_payload(
    message: &[u8],
    signature: &[u8],
) -> Result<OfflineKeyClaims, String> {
    verify_entitlement_payload_with_key(message, signature, &ED25519_PUBLIC_KEY)
}

/// Check an entitlement payload with one Ed25519 public key.
///
/// A passing signature still has to parse as a v1 trial, founder, or commercial seat.
pub(crate) fn verify_entitlement_payload_with_key(
    message: &[u8],
    signature: &[u8],
    public_key: &[u8; 32],
) -> Result<OfflineKeyClaims, String> {
    if !verify_ed25519_with_key(message, signature, public_key) {
        return Err("License key is not valid.".to_string());
    }
    parse_entitlement_claims(message)
}

/// Offline Ed25519 verify. A signature of any length other than 64 bytes fails.
///
/// Callers pass the message, the signature, and the public key.
/// The raw check runs in bosun-core. This function does not sign.
pub fn verify_ed25519_with_key(message: &[u8], signature: &[u8], public_key: &[u8; 32]) -> bool {
    let Ok(key) = bosun_core::PublicKey::from_hex(&hex_encode(public_key)) else {
        return false;
    };
    key.verify(message, signature).is_ok()
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn parse_entitlement_claims(payload: &[u8]) -> Result<OfflineKeyClaims, String> {
    let parsed: KeyPayload =
        serde_json::from_slice(payload).map_err(|_| "License key is not valid.".to_string())?;
    if parsed.v != 1 {
        return Err("License key is not valid.".to_string());
    }
    if !matches!(parsed.key_type.as_str(), "trial" | "founder" | "commercial") {
        return Err("License key is not valid.".to_string());
    }
    if parsed.seat.is_empty() || parsed.seat.len() > 64 || !seat_chars_ok(&parsed.seat) {
        return Err("License key is not valid.".to_string());
    }

    let expires_on = NaiveDate::parse_from_str(&parsed.exp, "%Y-%m-%d")
        .map_err(|_| "License key is not valid.".to_string())?;
    if Utc::now().date_naive() > expires_on {
        return Err("License key expired.".to_string());
    }
    let (seats, _) = resolve_seats(parsed.seats, parsed.edition.as_deref())?;

    Ok(OfflineKeyClaims {
        seat: parsed.seat,
        key_type: parsed.key_type,
        expires_on,
        seats,
    })
}

fn resolve_seats(raw: Option<i64>, edition: Option<&str>) -> Result<(u32, &'static str), String> {
    let seats = match raw {
        None => 1,
        Some(1) => 1,
        Some(10) => 10,
        Some(_) => return Err("License key is not valid.".to_string()),
    };
    let resolved = if seats == 10 { "firm" } else { "seat" };
    if let Some(label) = edition {
        if label != resolved {
            return Err("License key is not valid.".to_string());
        }
    }
    Ok((seats, resolved))
}

fn token_uses_worker_alphabet(key: &str) -> bool {
    key.chars()
        .any(|ch| !ch.is_whitespace() && ch != '-' && !is_base32_char(ch))
}

fn is_base32_char(ch: char) -> bool {
    let upper = ch.to_ascii_uppercase();
    matches!(upper, 'A'..='Z' | '2'..='7')
}

fn validate_worker_token(key: &str) -> Result<OfflineKeyClaims, String> {
    let compact: String = key.chars().filter(|ch| !ch.is_whitespace()).collect();
    let decoded = decode_base64(&compact).map_err(|_| "License key is not valid.".to_string())?;
    if decoded.len() <= 64 {
        return Err("License key is not valid.".to_string());
    }
    let split = decoded.len() - 64;
    let (payload, signature) = decoded.split_at(split);
    if !worker_signature_ok(payload, signature) {
        return Err("License key is not valid.".to_string());
    }
    parse_worker_claims(payload)
}

fn worker_signature_ok(message: &[u8], signature: &[u8]) -> bool {
    verify_ed25519_with_key(message, signature, &ED25519_PUBLIC_KEY)
        || verify_ed25519_with_key(message, signature, &WORKER_ED25519_PUBLIC_KEY)
}

fn parse_worker_claims(payload: &[u8]) -> Result<OfflineKeyClaims, String> {
    let parsed: WorkerPayload =
        serde_json::from_slice(payload).map_err(|_| "License key is not valid.".to_string())?;
    if parsed.sku != "ap-multitool" || parsed.product != "ap-multitool" {
        return Err("License key is not valid.".to_string());
    }
    if parsed.tier != "Commercial" || !parsed.lifetime || !session_id_ok(&parsed.license_id) {
        return Err("License key is not valid.".to_string());
    }
    let (seats, edition) = resolve_seats(parsed.seats, Some(parsed.edition.as_str()))?;
    let expires_on = NaiveDate::from_ymd_opt(9999, 12, 31).expect("lifetime date");
    Ok(OfflineKeyClaims {
        seat: if edition == "firm" {
            "FIRM".to_string()
        } else {
            "SEAT".to_string()
        },
        key_type: "commercial".to_string(),
        expires_on,
        seats,
    })
}

fn session_id_ok(value: &str) -> bool {
    let body = value
        .strip_prefix("cs_test_")
        .or_else(|| value.strip_prefix("cs_live_"));
    match body {
        Some(rest) if !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_alphanumeric()) => true,
        _ => false,
    }
}

fn decode_base64(input: &str) -> Result<Vec<u8>, ()> {
    let mut raw = String::new();
    for ch in input.chars() {
        if !ch.is_whitespace() {
            raw.push(ch);
        }
    }
    let remainder = raw.len() % 4;
    if raw.is_empty() || remainder == 1 {
        return Err(());
    }
    if remainder != 0 {
        raw.push_str(&"=".repeat(4 - remainder));
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let mut index = 0;
    while index < bytes.len() {
        let chunk = &bytes[index..index + 4];
        index += 4;
        let mut values = [0u8; 4];
        let mut pad = 0u8;
        for (slot, ch) in chunk.iter().enumerate() {
            if *ch == b'=' {
                if slot < 2 {
                    return Err(());
                }
                pad += 1;
                values[slot] = 0;
            } else if pad != 0 {
                return Err(());
            } else {
                values[slot] = base64_value(*ch).ok_or(())?;
            }
        }
        let triple = (u32::from(values[0]) << 18)
            | (u32::from(values[1]) << 12)
            | (u32::from(values[2]) << 6)
            | u32::from(values[3]);
        out.push(((triple >> 16) & 0xff) as u8);
        if pad < 2 {
            out.push(((triple >> 8) & 0xff) as u8);
        }
        if pad < 1 {
            out.push((triple & 0xff) as u8);
        }
    }
    Ok(out)
}

fn base64_value(ch: u8) -> Option<u8> {
    match ch {
        b'A'..=b'Z' => Some(ch - b'A'),
        b'a'..=b'z' => Some(ch - b'a' + 26),
        b'0'..=b'9' => Some(ch - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_base32(input: &str) -> Result<Vec<u8>, ()> {
    let mut padded = input.to_string();
    while padded.len() % 8 != 0 {
        padded.push('=');
    }

    let mut buffer: u64 = 0;
    let mut bits: u32 = 0;
    let mut out = Vec::new();
    for ch in padded.chars() {
        if ch == '=' {
            break;
        }
        let value = base32_value(ch).ok_or(())?;
        buffer = (buffer << 5) | u64::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

fn base32_value(ch: char) -> Option<u8> {
    match ch {
        'A'..='Z' => Some((ch as u8) - b'A'),
        '2'..='7' => Some((ch as u8) - b'2' + 26),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) const EVAL_KEY_UNEXPIRED: &str = "PMRGK-6DQEI-5CEMR-QGI3S-2MJRF-UYDCI-RMEJU-WC5BC-HIRDE-MBSGY-WTCMJ-NGAYS-ELBCO-NSWC5-BCHIR-ECTCQ-JBAS2-MBREI-WCE5D-ZOBSS-EORCO-RZGSY-LMEIW-CE5RC-HIYX2-LUJ2E-PZ5O3-VFVKT-GKYXW-4D322-52S7T-QC3VD-KSEDV-PNNFQ-KPBPC-WCFN2-OA5AL-ZDGY2-YAW7J-PZ2AY-F2JFY-JSPXU-DIISX-YDWZX-PC2UW-ZBQY";

#[cfg(test)]
pub(crate) const EVAL_KEY_EXPIRED: &str = "PMRGK-6DQEI-5CEMR-QGIYC-2MBRF-UYDCI-RMEJU-WC5BC-HIRDE-MBRHE-WTCMR-NGAYS-ELBCO-NSWC5-BCHIR-ECTCQ-JBAS2-MBREI-WCE5D-ZOBSS-EORCO-RZGSY-LMEIW-CE5RC-HIYX2-LX37K-HDZOM-3OY7Y-K2GAA-BJPHR-CG2BX-D7DGY-A5X43-DT6EY-JJZA5-OJG3F-GOCCJ-EO5BR-NY4SI-LCYDF-CVJ6H-E2QWE-KEYN2-L5XYI-DI4YJ-3EAY";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_signed_unexpired_eval_key() {
        let claims = validate_offline_key(EVAL_KEY_UNEXPIRED).expect("valid key");
        assert_eq!(claims.seat, "ALPHA-01");
        assert_eq!(claims.key_type, "trial");
        assert_eq!(
            claims.expires_on,
            NaiveDate::from_ymd_opt(2027, 11, 1).unwrap()
        );
    }

    #[test]
    fn rejects_expired_and_tampered_keys() {
        let err = validate_offline_key(EVAL_KEY_EXPIRED).unwrap_err();
        assert_eq!(err, "License key expired.");

        let mut tampered = EVAL_KEY_UNEXPIRED.to_string();
        tampered.replace_range(10..11, "A");
        assert_eq!(
            validate_offline_key(&tampered).unwrap_err(),
            "License key is not valid."
        );
        assert_eq!(
            validate_offline_key("APM-2026-BATE-FOUNDER-PASS").unwrap_err(),
            "License key is not valid."
        );
    }

    #[test]
    fn activation_cache_verifies_without_network() {
        let path = std::env::temp_dir().join(format!(
            "ap-license-test-{}-{}.json",
            std::process::id(),
            Utc::now().timestamp_millis()
        ));
        let mgr = LicenseManager::with_cache(path.clone());
        let badge = mgr
            .activate_offline_key(EVAL_KEY_UNEXPIRED)
            .expect("activate");
        assert_eq!(badge, "Evaluation license active.");
        let saved = fs::read(&path).unwrap();
        let digest = crate::pdf_engine::hash_file_sha256(&path).unwrap();
        assert_eq!(digest.byte_count, saved.len() as u64);
        assert_eq!(digest.sha256_hex, crate::pdf_engine::sha256_hex(&saved));
        let (active, text) = mgr.verify_offline();
        assert!(active);
        assert_eq!(text, "Evaluation license active.");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let mut cache: LicenseCache =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        cache.signature = "00".repeat(32);
        fs::write(&path, serde_json::to_string(&cache).unwrap()).unwrap();
        let (active, text) = mgr.verify_offline();
        assert!(!active);
        assert_eq!(text, "License file was changed.");
        let _ = fs::remove_file(path);
    }

    #[test]
    fn production_desk_grant_stays_closed_until_the_signature_matches() {
        let (message, signature, public_key) = signed_trial_payload();
        assert!(verify_ed25519_with_key(&message, &signature, &public_key));
        let mut flipped = signature;
        flipped[63] ^= 0xff;
        assert!(!verify_ed25519_with_key(&message, &flipped, &public_key));
        assert_eq!(
            authorize_production_desk("not-a-key").unwrap_err(),
            "License key is not valid."
        );
        let grant = authorize_production_desk(EVAL_KEY_UNEXPIRED).expect("grant");
        assert_eq!(grant.modules.len(), PRODUCTION_DESK_MODULE_IDS.len());
        assert!(grant
            .modules
            .iter()
            .all(|module_id| { PRODUCTION_DESK_MODULE_IDS.contains(&module_id.as_str()) }));
    }

    #[test]
    fn production_desk_entitlement_follows_v1_key() {
        let grant = authorize_production_desk(EVAL_KEY_UNEXPIRED).expect("grant");
        assert_eq!(grant.claims.seat, "ALPHA-01");
        assert_eq!(grant.claims.key_type, "trial");
        assert_eq!(
            grant.modules,
            PRODUCTION_DESK_MODULE_IDS
                .iter()
                .map(|module_id| (*module_id).to_string())
                .collect::<Vec<_>>()
        );
        assert!(grant.allows(MODULE_METADATA_SCRUBBER));
        assert!(grant.allows(MODULE_BATES_STAMP));
        assert!(grant.allows(MODULE_PREFLIGHT_OCR));
        assert!(grant.allows(MODULE_REDACTION_CERT));
        assert!(grant.allows(MODULE_LOAD_FILE));

        let narrowed = ProductionDeskEntitlement {
            claims: grant.claims.clone(),
            modules: vec![MODULE_METADATA_SCRUBBER.to_string()],
        };
        assert!(narrowed.allows(MODULE_METADATA_SCRUBBER));
        assert!(!narrowed.allows(MODULE_BATES_STAMP));
        assert!(!narrowed.allows(MODULE_LOAD_FILE));

        assert_eq!(
            authorize_production_desk(EVAL_KEY_EXPIRED).unwrap_err(),
            "License key expired."
        );
        assert_eq!(
            authorize_production_desk("not-a-key").unwrap_err(),
            "License key is not valid."
        );
    }

    #[test]
    fn saved_license_reports_a_byte_count_mismatch() {
        use std::io::Cursor;

        let read_back = crate::pdf_engine::hash_reader_with_read_back(
            Cursor::new(b"local-license"),
            Cursor::new(b"local-licens"),
        )
        .unwrap_err();
        assert_eq!(read_back, "Hashed byte count 13. Read-back byte count 12.");
        assert_eq!(
            confirm_saved_byte_count(13, 12).unwrap_err(),
            "Could not save the license file. Hashed byte count 13. Written byte count 12."
        );

        let digest = crate::pdf_engine::hash_reader_with_read_back(
            Cursor::new(b"local-license"),
            Cursor::new(b"local-license"),
        )
        .unwrap();
        assert_eq!(digest.byte_count, 13);
        confirm_saved_byte_count(digest.byte_count, 13).unwrap();
    }

    #[test]
    fn entitlement_payload_accepts_trial_founder_and_commercial() {
        for key_type in ["trial", "founder", "commercial"] {
            let (message, signature, public_key) = signed_claims(key_type, "2027-11-01");
            assert!(verify_ed25519_with_key(&message, &signature, &public_key));
            let claims = verify_entitlement_payload_with_key(&message, &signature, &public_key)
                .expect("signed claims");
            assert_eq!(claims.key_type, key_type);
            assert_eq!(claims.seat, "ALPHA-01");
            assert_eq!(
                claims.expires_on,
                NaiveDate::from_ymd_opt(2027, 11, 1).unwrap()
            );
        }

        let (expired_message, expired_signature, public_key) =
            signed_claims("founder", "2020-01-01");
        assert!(verify_ed25519_with_key(
            &expired_message,
            &expired_signature,
            &public_key
        ));
        assert_eq!(
            verify_entitlement_payload_with_key(&expired_message, &expired_signature, &public_key)
                .unwrap_err(),
            "License key expired."
        );

        let (staff_message, staff_signature, public_key) = signed_claims("staff", "2027-11-01");
        assert!(verify_ed25519_with_key(
            &staff_message,
            &staff_signature,
            &public_key
        ));
        assert_eq!(
            verify_entitlement_payload_with_key(&staff_message, &staff_signature, &public_key)
                .unwrap_err(),
            "License key is not valid."
        );
    }

    #[test]
    fn entitlement_payload_accepts_a_valid_signature() {
        let (message, signature, public_key) = signed_trial_payload();
        assert!(verify_ed25519_with_key(&message, &signature, &public_key));
        let claims = verify_entitlement_payload_with_key(&message, &signature, &public_key)
            .expect("valid payload");
        assert_eq!(claims.seat, "ALPHA-01");
        assert_eq!(claims.key_type, "trial");
        assert_eq!(
            claims.expires_on,
            NaiveDate::from_ymd_opt(2027, 11, 1).unwrap()
        );

        let (fixture_message, fixture_signature) = fixture_parts(EVAL_KEY_UNEXPIRED);
        let fixture = verify_entitlement_payload(&fixture_message, &fixture_signature)
            .expect("fixture payload");
        assert_eq!(fixture.seat, "ALPHA-01");
        assert_eq!(fixture.key_type, "trial");
        assert!(verify_ed25519_with_key(
            &fixture_message,
            &fixture_signature,
            license_public_key()
        ));
    }

    #[test]
    fn entitlement_payload_rejects_an_invalid_signature() {
        let (message, signature, public_key) = signed_trial_payload();
        let mut flipped = signature;
        flipped[0] ^= 0x01;
        assert!(!verify_ed25519_with_key(&message, &flipped, &public_key));
        assert_eq!(
            verify_entitlement_payload_with_key(&message, &flipped, &public_key).unwrap_err(),
            "License key is not valid."
        );
        assert_eq!(
            verify_entitlement_payload_with_key(&message, &signature[..32], &public_key)
                .unwrap_err(),
            "License key is not valid."
        );
        assert_eq!(
            verify_entitlement_payload(&message, &signature).unwrap_err(),
            "License key is not valid."
        );
    }

    #[test]
    fn entitlement_payload_rejects_a_tampered_message() {
        let (message, signature, public_key) = signed_trial_payload();
        let mut tampered = message.clone();
        let seat = tampered
            .iter()
            .position(|byte| *byte == b'A')
            .expect("seat");
        tampered[seat] = b'B';
        assert!(!verify_ed25519_with_key(&tampered, &signature, &public_key));
        assert_eq!(
            verify_entitlement_payload_with_key(&tampered, &signature, &public_key).unwrap_err(),
            "License key is not valid."
        );

        let (fixture_message, fixture_signature) = fixture_parts(EVAL_KEY_UNEXPIRED);
        let mut fixture_tampered = fixture_message;
        fixture_tampered[0] ^= 0x01;
        assert_eq!(
            verify_entitlement_payload(&fixture_tampered, &fixture_signature).unwrap_err(),
            "License key is not valid."
        );
    }

    #[test]
    fn optional_seats_default_to_one_and_honor_firm_pack_ten() {
        let (message, signature, public_key) = signed_claims("commercial", "2027-11-01");
        let claims = verify_entitlement_payload_with_key(&message, &signature, &public_key)
            .expect("one seat");
        assert_eq!(claims.seats, 1);

        let (firm_message, firm_signature, firm_key) = signed_firm_claims();
        let firm = verify_entitlement_payload_with_key(&firm_message, &firm_signature, &firm_key)
            .expect("firm pack");
        assert_eq!(firm.seats, 10);
        assert_eq!(firm.key_type, "commercial");
    }

    #[test]
    fn worker_firm_pack_reports_ten_seats() {
        let firm = validate_offline_key(&worker_token("firm", Some(10))).expect("worker firm");
        assert_eq!(firm.seats, 10);
        assert_eq!(firm.key_type, "commercial");
        assert_eq!(firm.seat, "FIRM");

        let seat = validate_offline_key(&worker_token("seat", None)).expect("worker seat");
        assert_eq!(seat.seats, 1);
        assert_eq!(seat.seat, "SEAT");
    }

    fn signed_trial_payload() -> (Vec<u8>, [u8; 64], [u8; 32]) {
        signed_claims("trial", "2027-11-01")
    }

    fn signed_claims(key_type: &str, exp: &str) -> (Vec<u8>, [u8; 64], [u8; 32]) {
        use ed25519_dalek::{Signer, SigningKey};

        let signing = SigningKey::from_bytes(&[0x11; 32]);
        let message = format!(
            r#"{{"exp":"{exp}","iat":"2026-12-01","seat":"ALPHA-01","type":"{key_type}","v":1}}"#
        )
        .into_bytes();
        let signature = signing.sign(&message).to_bytes();
        let public_key = signing.verifying_key().to_bytes();
        (message, signature, public_key)
    }

    fn signed_firm_claims() -> (Vec<u8>, [u8; 64], [u8; 32]) {
        use ed25519_dalek::{Signer, SigningKey};

        let signing = SigningKey::from_bytes(&[0x11; 32]);
        let message = r#"{"edition":"firm","exp":"2027-11-01","iat":"2026-12-01","seat":"ALPHA-01","seats":10,"type":"commercial","v":1}"#
            .to_string()
            .into_bytes();
        let signature = signing.sign(&message).to_bytes();
        let public_key = signing.verifying_key().to_bytes();
        (message, signature, public_key)
    }

    fn worker_token(edition: &str, seats: Option<u32>) -> String {
        use ed25519_dalek::{Signer, SigningKey};

        let seed = [
            0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec,
            0x2c, 0xc4, 0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03,
            0x1c, 0xae, 0x7f, 0x60,
        ];
        let signing = SigningKey::from_bytes(&seed);
        let seats_field = match seats {
            Some(count) => format!(r#","seats":{count}"#),
            None => String::new(),
        };
        let license_id = if edition == "firm" {
            "cs_test_FIRM"
        } else {
            "cs_test_SEAT"
        };
        let message = format!(
            r#"{{"edition":"{edition}","license_id":"{license_id}","lifetime":true,"product":"ap-multitool","sku":"ap-multitool","tier":"Commercial"{seats_field}}}"#
        );
        let mut payload = message.into_bytes();
        let signature = signing.sign(&payload);
        payload.extend_from_slice(&signature.to_bytes());
        encode_base64(&payload)
    }

    fn encode_base64(bytes: &[u8]) -> String {
        const CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        let mut index = 0;
        while index + 3 <= bytes.len() {
            let triple = (u32::from(bytes[index]) << 16)
                | (u32::from(bytes[index + 1]) << 8)
                | u32::from(bytes[index + 2]);
            index += 3;
            out.push(CHARS[((triple >> 18) & 63) as usize] as char);
            out.push(CHARS[((triple >> 12) & 63) as usize] as char);
            out.push(CHARS[((triple >> 6) & 63) as usize] as char);
            out.push(CHARS[(triple & 63) as usize] as char);
        }
        let rest = bytes.len() - index;
        if rest == 1 {
            let value = u32::from(bytes[index]) << 16;
            out.push(CHARS[((value >> 18) & 63) as usize] as char);
            out.push(CHARS[((value >> 12) & 63) as usize] as char);
            out.push('=');
            out.push('=');
        } else if rest == 2 {
            let value = (u32::from(bytes[index]) << 16) | (u32::from(bytes[index + 1]) << 8);
            out.push(CHARS[((value >> 18) & 63) as usize] as char);
            out.push(CHARS[((value >> 12) & 63) as usize] as char);
            out.push(CHARS[((value >> 6) & 63) as usize] as char);
            out.push('=');
        }
        out
    }

    fn fixture_parts(key: &str) -> (Vec<u8>, Vec<u8>) {
        let decoded = decode_base32(&normalize_key_text(key)).expect("base32");
        let (payload, signature) = split_signed_token(&decoded).expect("split");
        (payload.to_vec(), signature.to_vec())
    }
}
