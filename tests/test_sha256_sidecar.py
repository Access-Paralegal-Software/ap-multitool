"""SHA-256 sidecar bytes for v1.0.1 Windows and macOS artifact names.

Author: Alan Woodyard.
"""

import importlib.util
import re
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "write_sha256_sidecar.py"

pytestmark = pytest.mark.core


def load_writer():
    spec = importlib.util.spec_from_file_location("write_sha256_sidecar", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_sidecar_is_lf_utf8_without_bom(tmp_path):
    windows = tmp_path / "ap-multitool-v1.0.1-windows-x64.exe"
    macos = tmp_path / "APMultitool_Setup_v1.0.1.dmg"
    windows.write_bytes(b"windows-v1.0.1")
    macos.write_bytes(b"macos-v1.0.1")
    writer = load_writer()
    sums = tmp_path / "SHA256SUMS.txt"
    sidecars = writer.write_sidecars([windows, macos], sums_path=sums)
    for sidecar, source in zip(sidecars, [windows, macos], strict=True):
        raw = sidecar.read_bytes()
        assert not raw.startswith(b"\xef\xbb\xbf")
        assert b"\r" not in raw
        assert raw.endswith(b"\n")
        assert raw.count(b"\n") == 1
        digest, name = raw.decode("utf-8").split("  ")
        assert name == f"{source.name}\n"
        assert digest == writer.sha256_file(source)
        assert digest == digest.lower()
        assert len(digest) == 64
    sums_raw = sums.read_bytes()
    assert not sums_raw.startswith(b"\xef\xbb\xbf")
    assert b"\r" not in sums_raw
    assert sums_raw.count(b"\n") == 2


def test_release_notes_list_seat_and_firm_pack_prices():
    readme = (ROOT / "README.md").read_text(encoding="utf-8")
    portal = (ROOT / "web" / "portal" / "index.html").read_text(encoding="utf-8")
    docs = (ROOT / "docs" / "index.html").read_text(encoding="utf-8")
    assert "$199 per seat per year" in readme
    assert "$149 per seat per year" in readme
    assert "Firm Pack is $1,199" in readme
    assert "Firm Pack price was $499" in readme
    assert "\u2014" not in readme
    assert "Alan Woodyard" in readme
    for page in (portal, docs):
        assert "$199" in page
        assert "$1,199" in page
        assert "per seat per year" in page
        assert "Firm Pack" in page
        assert "$30" not in page
        assert "ap-multitool-v1.0.1-windows-x64.exe" in page
        assert "APMultitool_Setup_v1.0.1.dmg" in page
        assert "ap-multitool-v1.0.1-windows-x64.exe.sha256" in page
        assert "APMultitool_Setup_v1.0.1.dmg.sha256" in page
        assert "APMultitool-windows-beta.exe" not in page
        assert "mailto:info@accessparalegalservices.com?subject=AP%20Multitool" not in page
        assert "checkout-links.js" in page
        assert "\u2014" not in page
        assert "Alan Woodyard" in page


def test_checkout_links_publish_live_stripe_urls():
    seat = "https://buy.stripe.com/8x2eVfehu4Ql0Mn6PpejK00"
    firm_pack = "https://buy.stripe.com/dRm6oJa1e3Mh52DddNejK01"
    paths = (
        ROOT / "web" / "portal" / "checkout-links.js",
        ROOT / "docs" / "checkout-links.js",
    )
    for path in paths:
        text = path.read_text(encoding="utf-8")
        assert seat in text
        assert firm_pack in text
        assert 'author: "Alan Woodyard"' in text
        assert "\u2014" not in text


BANNED_BUZZWORDS = (
    "leverage",
    "seamless",
    "robust",
    "cutting-edge",
    "cutting edge",
    "next-generation",
    "next-gen",
    "unlock",
    "empower",
    "synergy",
    "streamline",
    "holistic",
    "turnkey",
    "disrupt",
    "revolutionary",
    "world-class",
    "world class",
    "best-in-class",
    "best in class",
    "game-changer",
    "frictionless",
    "paradigm",
    "utilize",
    "unparalleled",
    "state-of-the-art",
    "enterprise-grade",
    "mission-critical",
    "supercharge",
    "innovative",
    "scalable",
    "ecosystem",
)

LEGAL_PHRASES = (
    "Alan Woodyard / Access Paralegal Services",
    "100% local document processing",
    "zero file uploads to Access Paralegal Services servers",
    "Seat License is $199 per year for 1 seat",
    "Firm Pack is $1,199 per year for up to 10 seats in one firm",
    "Billing is annual",
    "14-day refund policy",
    "The attorney is responsible for the final redaction check and for privilege verification",
)


def assert_plain_legal_prose(text: str) -> None:
    assert "\u2014" not in text
    assert "\u2013" not in text
    assert re.search(r"\([^()]*\(", text) is None
    lowered = text.lower()
    for word in BANNED_BUZZWORDS:
        assert re.search(rf"\b{re.escape(word)}\b", lowered) is None


def test_legal_pages_headers_and_doctor_contract():
    portal = ROOT / "web" / "portal"
    pages = (
        ROOT / "docs" / "TERMS.md",
        ROOT / "docs" / "PRIVACY.md",
        portal / "terms.html",
        portal / "privacy.html",
    )
    for path in pages:
        text = path.read_text(encoding="utf-8")
        for phrase in LEGAL_PHRASES:
            assert phrase in text
        assert_plain_legal_prose(text)
    index = (portal / "index.html").read_text(encoding="utf-8")
    seat_at = index.index('id="btn-seat-purchase"')
    firm_at = index.index('id="btn-firm-pack"')
    footer = index[index.index("<footer>"):]
    for chunk in (index[seat_at:firm_at], index[firm_at:index.index("</section>", firm_at)], footer):
        assert 'href="/terms.html"' in chunk
        assert 'href="/privacy.html"' in chunk
    headers = (portal / "_headers").read_text(encoding="utf-8")
    assert "X-Content-Type-Options: nosniff" in headers
    assert "X-Frame-Options: DENY" in headers
    assert "Referrer-Policy: strict-origin-when-cross-origin" in headers
    assert "Permissions-Policy: camera=(), microphone=(), geolocation=()" in headers
    policy = headers.split("Content-Security-Policy:", 1)[1].strip()
    assert policy == (
        "default-src 'self'; "
        "script-src 'self' https://analytics.alanwoodyard.com; "
        "style-src 'self' 'unsafe-inline'; "
        "img-src 'self' data:; "
        "connect-src 'self' https://analytics.alanwoodyard.com; "
        "object-src 'none'; "
        "base-uri 'self'; "
        "frame-ancestors 'none'; "
        "form-action 'self'"
    )
    script_src = policy.split("script-src ", 1)[1].split(";", 1)[0]
    assert "'unsafe-inline'" not in script_src
    assert "'unsafe-eval'" not in policy
    cli = (ROOT / "apps" / "cli" / "src" / "ap_cli" / "main.py").read_text(encoding="utf-8")
    desk = (ROOT / "packages" / "ap-core" / "src" / "ap_core" / "production_desk.py").read_text(encoding="utf-8")
    assert 'add_parser("doctor"' in cli
    assert "def doctor_report" in desk
    for field in (
        "version",
        "rust_production_desk_available",
        "license_valid",
        "tier",
        "edition",
        "seats",
        "expires_at_iso",
    ):
        assert field in desk
    assert DOCTOR_VERSION_LITERAL in desk


DOCTOR_VERSION_LITERAL = 'DOCTOR_VERSION = "1.0.1"'
