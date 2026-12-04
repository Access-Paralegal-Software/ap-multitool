"""v1.0.1 evaluation keys and the release notes that describe them.

Author: Alan Woodyard.
"""

import base64
import importlib.util
import json
from pathlib import Path

import pytest
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "generate_eval_keys.py"


def load_issuer():
    spec = importlib.util.spec_from_file_location("generate_eval_keys", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def decode_key(text: str) -> tuple[bytes, bytes]:
    compact = text.replace("-", "")
    raw = base64.b32decode(compact + ("=" * ((-len(compact)) % 8)))
    dot = raw.index(b".")
    return raw[:dot], raw[dot + 1 :]


def test_issue_key_is_ed25519(monkeypatch):
    seed = bytes(range(32))
    monkeypatch.setenv("AP_MULTITOOL_ED25519_SEED", seed.hex())
    key = load_issuer().issue_key("ALPHA-01", 14)
    payload, signature = decode_key(key)
    assert len(signature) == 64
    claims = json.loads(payload)
    assert claims["v"] == 1
    assert claims["type"] == "trial"
    assert claims["seat"] == "ALPHA-01"
    assert set(claims) == {"v", "type", "seat", "iat", "exp"}
    Ed25519PrivateKey.from_private_bytes(seed).public_key().verify(signature, payload)


def test_seed_accepts_base64(monkeypatch):
    seed = bytes(range(32))
    monkeypatch.setenv("AP_MULTITOOL_ED25519_SEED", base64.b64encode(seed).decode("ascii"))
    key = load_issuer().issue_key("SEAT_1", 1)
    payload, signature = decode_key(key)
    assert json.loads(payload)["seat"] == "SEAT_1"
    assert len(signature) == 64


def test_missing_or_short_seed_exits(monkeypatch):
    issuer = load_issuer()
    monkeypatch.delenv("AP_MULTITOOL_ED25519_SEED", raising=False)
    with pytest.raises(SystemExit):
        issuer.issue_key("ALPHA-01", 14)
    monkeypatch.setenv("AP_MULTITOOL_ED25519_SEED", base64.b64encode(b"short").decode("ascii"))
    with pytest.raises(SystemExit):
        issuer.issue_key("ALPHA-01", 14)


def test_generator_source_is_ed25519():
    source = SCRIPT.read_text(encoding="utf-8")
    assert "Ed25519PrivateKey" in source
    assert "import hmac" not in source
    assert "hmac.new" not in source


def test_release_docs_keep_v100_hmac_and_v101_ed25519_distinct():
    readme = (ROOT / "README.md").read_text(encoding="utf-8")
    release = (ROOT / "RELEASE_VERIFICATION.md").read_text(encoding="utf-8")
    combined = f"{readme}\n{release}"
    assert "100% coverage" not in combined.lower()
    assert "https://github.com/woodyardae/marlinspike" not in combined
    assert "\u2014" not in combined
    assert "first 8 bytes of an HMAC-SHA256 tag" in readme
    assert "first 8 bytes of an HMAC-SHA256 tag" in release
    assert "not the shipped v1.0.0 release" in readme
    assert "not the shipped v1.0.0 release" in release
    assert "64-byte Ed25519 signature" in readme
    assert "64-byte Ed25519 signature" in release
