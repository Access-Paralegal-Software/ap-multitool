//! Offline checks for the shared canonical vector fixture.
//!
//! SHA-256 and Ed25519 checks call bosun-core.
//! The fixture attribution is Alan Woodyard.
//! Author: Alan Woodyard.

use std::io::{Cursor, Read};

use ap_desktop_slint::licensing;
use ap_desktop_slint::pdf_engine;
use bosun_core::CHUNK_BYTES;
use serde::Deserialize;

const FIXTURE: &str = include_str!("../../../fixtures/canonical-vectors.json");
const SCHEMA: &str = "marlinspike.canonical-vectors.v1";
const ATTRIBUTION: &str = "Copyright (c) 2026 Alan Woodyard <aewoodyard@gmail.com>";
const SHA_LABELS: [&str; 4] = ["empty", "abc", "nist-448-bit", "chunk-boundary"];
const ED_LABELS: [&str; 3] = ["rfc8032-empty", "rfc8032-one-byte", "rfc8032-two-byte"];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CanonicalVectors {
    attribution: String,
    schema: String,
    sha256: Vec<ShaVector>,
    ed25519: Vec<EdVector>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShaVector {
    label: String,
    #[serde(default)]
    utf8: Option<String>,
    #[serde(rename = "repeatByte", default)]
    repeat_byte: Option<u8>,
    #[serde(default)]
    times: Option<usize>,
    digest: String,
    bytes: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EdVector {
    label: String,
    #[serde(rename = "publicKeyHex")]
    public_key_hex: String,
    #[serde(rename = "publicKeyPem")]
    public_key_pem: String,
    #[serde(rename = "signatureHex")]
    signature_hex: String,
    #[serde(rename = "messageHex")]
    message_hex: String,
    #[serde(rename = "messageUtf8", default)]
    message_utf8: Option<String>,
}

struct ProbeReader<'a> {
    data: &'a [u8],
    offset: usize,
    asked: Vec<usize>,
    returned: Vec<usize>,
}

impl Read for ProbeReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.asked.push(buf.len());
        if self.offset >= self.data.len() {
            self.returned.push(0);
            return Ok(0);
        }
        let take = (self.data.len() - self.offset).min(buf.len());
        buf[..take].copy_from_slice(&self.data[self.offset..self.offset + take]);
        self.offset += take;
        self.returned.push(take);
        Ok(take)
    }
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn decode_hex(label: &str, text: &str) -> Vec<u8> {
    assert!(text.len() % 2 == 0, "{label} hex length");
    let raw = text.as_bytes();
    let mut out = Vec::with_capacity(text.len() / 2);
    for pair in raw.chunks(2) {
        let hi = hex_val(pair[0]).unwrap_or_else(|| panic!("{label} hex digit"));
        let lo = hex_val(pair[1]).unwrap_or_else(|| panic!("{label} hex digit"));
        out.push((hi << 4) | lo);
    }
    out
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut index = 0;
    while index + 3 <= data.len() {
        let packed =
            ((data[index] as u32) << 16) | ((data[index + 1] as u32) << 8) | data[index + 2] as u32;
        out.push(TABLE[((packed >> 18) & 63) as usize] as char);
        out.push(TABLE[((packed >> 12) & 63) as usize] as char);
        out.push(TABLE[((packed >> 6) & 63) as usize] as char);
        out.push(TABLE[(packed & 63) as usize] as char);
        index += 3;
    }
    let rest = data.len() - index;
    if rest == 1 {
        let packed = (data[index] as u32) << 16;
        out.push(TABLE[((packed >> 18) & 63) as usize] as char);
        out.push(TABLE[((packed >> 12) & 63) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rest == 2 {
        let packed = ((data[index] as u32) << 16) | ((data[index + 1] as u32) << 8);
        out.push(TABLE[((packed >> 18) & 63) as usize] as char);
        out.push(TABLE[((packed >> 12) & 63) as usize] as char);
        out.push(TABLE[((packed >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

fn public_key_pem(raw: &[u8]) -> String {
    assert_eq!(raw.len(), 32);
    let mut der = Vec::with_capacity(44);
    der.extend_from_slice(&[
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ]);
    der.extend_from_slice(raw);
    format!(
        "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
        base64_encode(&der)
    )
}

fn sha_material(vector: &ShaVector) -> Vec<u8> {
    match (&vector.utf8, vector.repeat_byte, vector.times) {
        (Some(text), None, None) => text.as_bytes().to_vec(),
        (None, Some(byte), Some(times)) => vec![byte; times],
        _ => panic!(
            "{} must set utf8, or repeatByte together with times",
            vector.label
        ),
    }
}

fn load_vectors() -> CanonicalVectors {
    for banned in [
        "Meridian",
        "Pennant",
        "secretKey",
        "privateKey",
        "BEGIN PRIVATE",
        "proprietary",
    ] {
        assert!(
            !FIXTURE.contains(banned),
            "fixture must not contain {banned}"
        );
    }
    serde_json::from_str(FIXTURE).expect("canonical vector schema")
}

#[test]
fn canonical_vectors_match_streaming_sha256_read_back_and_ed25519() {
    let fixture = load_vectors();
    assert_eq!(fixture.attribution, ATTRIBUTION);
    assert!(fixture.attribution.contains("Alan Woodyard"));
    assert_eq!(fixture.schema, SCHEMA);
    assert_eq!(fixture.sha256.len(), SHA_LABELS.len());
    assert_eq!(fixture.ed25519.len(), ED_LABELS.len());

    for (vector, expected_label) in fixture.sha256.iter().zip(SHA_LABELS) {
        assert_eq!(vector.label, expected_label);
        assert_eq!(vector.digest.len(), 64, "{}", vector.label);
        assert!(
            vector
                .digest
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
            "{} digest must be lowercase hex",
            vector.label
        );
        let material = sha_material(vector);
        assert_eq!(material.len() as u64, vector.bytes, "{}", vector.label);
        assert_eq!(CHUNK_BYTES, 65536);

        let shared = bosun_core::hash_bytes(&material).expect(&vector.label);
        assert_eq!(shared.bytes, vector.bytes, "{}", vector.label);
        assert_eq!(shared.hex, vector.digest, "{}", vector.label);

        let mut reader = ProbeReader {
            data: &material,
            offset: 0,
            asked: Vec::new(),
            returned: Vec::new(),
        };
        let digest = pdf_engine::stream_sha256_digest(&mut reader).expect(&vector.label);
        assert!(
            reader.asked.iter().all(|size| *size == CHUNK_BYTES),
            "{} reads must ask for 64 KiB",
            vector.label
        );
        let updates = reader.returned.iter().filter(|size| **size > 0).count();
        let expected_updates = material.len().div_ceil(CHUNK_BYTES);
        assert_eq!(updates, expected_updates, "{}", vector.label);
        assert_eq!(digest.byte_count, shared.bytes, "{}", vector.label);
        assert_eq!(digest.sha256_hex, shared.hex, "{}", vector.label);
        assert_eq!(digest.sha256_hex, pdf_engine::sha256_hex(&material));

        let matched = pdf_engine::hash_reader_with_read_back(
            Cursor::new(material.as_slice()),
            Cursor::new(material.as_slice()),
        )
        .expect(&vector.label);
        assert_eq!(matched.byte_count, vector.bytes);
        assert_eq!(matched.sha256_hex, vector.digest);
        pdf_engine::confirm_read_back_count(matched.byte_count, vector.bytes).expect(&vector.label);

        let short = if material.is_empty() {
            vec![0u8]
        } else {
            material[..material.len() - 1].to_vec()
        };
        let mismatch = format!(
            "Hashed byte count {}. Read-back byte count {}.",
            material.len(),
            short.len()
        );
        assert_eq!(
            pdf_engine::hash_reader_with_read_back(
                Cursor::new(material.as_slice()),
                Cursor::new(short.as_slice()),
            )
            .expect_err(&vector.label),
            mismatch
        );
        assert_eq!(
            pdf_engine::confirm_read_back_count(material.len() as u64, short.len() as u64)
                .expect_err(&vector.label),
            mismatch
        );
    }

    let boundary = fixture
        .sha256
        .iter()
        .find(|vector| vector.label == "chunk-boundary")
        .expect("chunk-boundary");
    assert_eq!(boundary.repeat_byte, Some(97));
    assert_eq!(boundary.times, Some(65537));
    assert_eq!(boundary.bytes, 65537);
    assert!(boundary.utf8.is_none());
    let boundary_bytes = sha_material(boundary);
    let mut boundary_reader = ProbeReader {
        data: &boundary_bytes,
        offset: 0,
        asked: Vec::new(),
        returned: Vec::new(),
    };
    let boundary_digest =
        pdf_engine::stream_sha256_digest(&mut boundary_reader).expect("chunk-boundary");
    assert_eq!(
        boundary_reader.returned,
        vec![CHUNK_BYTES, 1, 0],
        "65537 bytes cross one 64 KiB read"
    );
    assert_eq!(boundary_digest.sha256_hex, boundary.digest);
    let shared_boundary = bosun_core::hash_bytes(&boundary_bytes).expect("chunk-boundary");
    assert_eq!(shared_boundary.bytes, boundary.bytes);
    assert_eq!(shared_boundary.hex, boundary.digest);
    assert_eq!(shared_boundary.updates, 2);

    for (vector, expected_label) in fixture.ed25519.iter().zip(ED_LABELS) {
        assert_eq!(vector.label, expected_label);
        let public_key = decode_hex(&vector.label, &vector.public_key_hex);
        let signature = decode_hex(&vector.label, &vector.signature_hex);
        let message = decode_hex(&vector.label, &vector.message_hex);
        assert_eq!(public_key.len(), 32, "{}", vector.label);
        assert_eq!(signature.len(), 64, "{}", vector.label);
        assert_eq!(
            vector.public_key_pem,
            public_key_pem(&public_key),
            "{}",
            vector.label
        );
        match std::str::from_utf8(&message) {
            Ok(text) => assert_eq!(
                vector.message_utf8.as_deref(),
                Some(text),
                "{}",
                vector.label
            ),
            Err(_) => assert!(vector.message_utf8.is_none(), "{}", vector.label),
        }

        let key_bytes: [u8; 32] = public_key.as_slice().try_into().expect("32 byte key");
        let key = bosun_core::PublicKey::from_hex(&vector.public_key_hex)
            .unwrap_or_else(|err| panic!("{}: {err}", vector.label));
        key.verify(&message, &signature)
            .unwrap_or_else(|err| panic!("{}: {err}", vector.label));
        let from_pem = bosun_core::PublicKey::from_spki_pem(&vector.public_key_pem)
            .unwrap_or_else(|err| panic!("{} pem: {err}", vector.label));
        assert_eq!(
            from_pem.to_spki_pem(),
            vector.public_key_pem,
            "{}",
            vector.label
        );
        from_pem
            .verify_hex(&message, &vector.signature_hex)
            .unwrap_or_else(|err| panic!("{} pem verify: {err}", vector.label));
        assert!(
            licensing::verify_ed25519_with_key(&message, &signature, &key_bytes),
            "{}",
            vector.label
        );

        let mut tampered = signature.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(
            key.verify(&message, &tampered).is_err(),
            "{} must reject a changed signature",
            vector.label
        );
        assert!(
            !licensing::verify_ed25519_with_key(&message, &tampered, &key_bytes),
            "{} must reject a changed signature",
            vector.label
        );
    }
}
