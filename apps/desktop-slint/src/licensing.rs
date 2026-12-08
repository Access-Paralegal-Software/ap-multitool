use std::fs;
use std::path::PathBuf;

use chrono::{NaiveDate, Utc};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const LOCAL_PEPPER: &str = "APM_OFFLINE_SECRET_SALT_2026";
const ED25519_PUBLIC_KEY: [u8; 32] = [
    137, 56, 131, 15, 48, 55, 233, 162, 240, 71, 214, 181, 73, 48, 237, 252, 216, 56, 131, 141, 97,
    67, 201, 173, 168, 24, 177, 47, 170, 136, 133, 220,
];
const FOUNDER_PASS_URL: &str = "https://buy.stripe.com/eVqfZj0mc0Owb0Ch178Vi00";

pub const MODULE_METADATA_SCRUBBER: &str = "metadata_scrubber";
pub const MODULE_BATES_STAMP: &str = "bates_stamp";
pub const MODULE_PREFLIGHT_OCR: &str = "preflight_ocr";
pub const MODULE_REDACTION_CERT: &str = "redaction_cert";

pub const PRODUCTION_DESK_MODULE_IDS: [&str; 4] = [
    MODULE_METADATA_SCRUBBER,
    MODULE_BATES_STAMP,
    MODULE_PREFLIGHT_OCR,
    MODULE_REDACTION_CERT,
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
}

#[derive(Deserialize)]
struct KeyPayload {
    v: u32,
    #[serde(rename = "type")]
    key_type: String,
    seat: String,
    exp: String,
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
        let mut hasher = Sha256::new();
        hasher.update(payload.as_bytes());
        format!("{:x}", hasher.finalize())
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
        fs::write(&self.cache_path, json)
            .map_err(|e| format!("Could not save the license file: {e}"))?;
        Ok(badge_for(&claims))
    }

    pub fn open_store() {
        let _ = webbrowser::open(FOUNDER_PASS_URL);
    }
}

pub fn validate_offline_key(key: &str) -> Result<OfflineKeyClaims, String> {
    let compact = normalize_key_text(key);
    if compact.len() < 16 {
        return Err("License key is not valid.".to_string());
    }

    let decoded = decode_base32(&compact).map_err(|_| "License key is not valid.".to_string())?;
    let dot = decoded
        .iter()
        .position(|byte| *byte == b'.')
        .ok_or_else(|| "License key is not valid.".to_string())?;
    let payload = &decoded[..dot];
    let sig = &decoded[dot + 1..];
    if sig.len() != 64 || !verify_ed25519(payload, sig) {
        return Err("License key is not valid.".to_string());
    }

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

    Ok(OfflineKeyClaims {
        seat: parsed.seat,
        key_type: parsed.key_type,
        expires_on,
    })
}

/// Authorize the local production desk from a v1.0.1 Ed25519 key.
///
/// Trial, founder, and commercial keys that pass validate_offline_key receive all four module ids.
/// The check uses the compiled public key and the key text supplied by the caller.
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

fn verify_ed25519(message: &[u8], signature: &[u8]) -> bool {
    let Ok(signature) = Signature::from_slice(signature) else {
        return false;
    };
    let Ok(public_key) = VerifyingKey::from_bytes(&ED25519_PUBLIC_KEY) else {
        return false;
    };
    public_key.verify(message, &signature).is_ok()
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
        let (active, text) = mgr.verify_offline();
        assert!(active);
        assert_eq!(text, "Evaluation license active.");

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

        let narrowed = ProductionDeskEntitlement {
            claims: grant.claims.clone(),
            modules: vec![MODULE_METADATA_SCRUBBER.to_string()],
        };
        assert!(narrowed.allows(MODULE_METADATA_SCRUBBER));
        assert!(!narrowed.allows(MODULE_BATES_STAMP));

        assert_eq!(
            authorize_production_desk(EVAL_KEY_EXPIRED).unwrap_err(),
            "License key expired."
        );
        assert_eq!(
            authorize_production_desk("not-a-key").unwrap_err(),
            "License key is not valid."
        );
    }
}
