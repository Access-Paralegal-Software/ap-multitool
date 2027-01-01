"""Tests for the v1.0.2 vertical landing pages.

Author: Alan Woodyard / Access Paralegal Services.
"""

import re
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
PORTAL = ROOT / "web" / "portal"
INSURANCE_PAGE = PORTAL / "insurance-claim-packets.html"
CONSTRUCTION_PAGE = PORTAL / "construction-closeout-binders.html"
CHECKOUT_JS = PORTAL / "checkout-links.js"
STYLES_CSS = PORTAL / "styles.css"

pytestmark = pytest.mark.core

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

FORBIDDEN_CLAIMS = (
    "guaranteed safe redaction",
    "guaranteed redaction",
    "100% safe redaction",
    "guaranteed compliance",
    "legal admissibility",
    "legally admissible",
    "court-admissible",
    "guaranteed admissible",
)

REQUIRED_ATTRIBUTION = "Alan Woodyard / Access Paralegal Services"


def assert_clean_prose(text: str, *, check_parentheticals: bool = True) -> None:
    assert "\u2014" not in text, "Em-dash found"
    assert "\u2013" not in text, "En-dash found"
    if check_parentheticals:
        assert re.search(r"\([^()]*\(", text) is None, "Stacked parenthetical found"
    lowered = text.lower()
    for word in BANNED_BUZZWORDS:
        assert re.search(rf"\b{re.escape(word)}\b", lowered) is None, f"Banned buzzword found: {word}"
    for claim in FORBIDDEN_CLAIMS:
        assert claim not in lowered, f"Forbidden claim found: {claim}"


def test_vertical_pages_exist_and_follow_prose_rules():
    for path in (INSURANCE_PAGE, CONSTRUCTION_PAGE):
        assert path.exists(), f"Missing {path}"
        text = path.read_text(encoding="utf-8")
        assert_clean_prose(text, check_parentheticals=True)
    assert CHECKOUT_JS.exists(), f"Missing {CHECKOUT_JS}"
    assert_clean_prose(CHECKOUT_JS.read_text(encoding="utf-8"), check_parentheticals=False)


def test_insurance_claim_packets_page_contract():
    text = INSURANCE_PAGE.read_text(encoding="utf-8")
    assert "Insurance Claim Packets" in text
    assert "$199" in text
    assert "$249" in text
    assert "per year" in text
    assert "v1.0.2" in text
    assert "ap-multitool-v1.0.2-windows-x64.exe" in text
    assert "APMultitool_Setup_v1.0.2.dmg" in text
    assert ".DAT" in text
    assert ".OPT" in text
    assert "zero-upload local processing" in text.lower()
    assert "signed sha-256 receipts" in text.lower()
    assert "checkout-links.js" in text
    assert 'id="btn-insurance-standard"' in text
    assert 'id="btn-insurance-desk"' in text
    assert REQUIRED_ATTRIBUTION in text
    assert 'href="/terms.html"' in text
    assert 'href="/privacy.html"' in text
    assert 'href="https://buy.stripe.com/' not in text
    assert 'href="https://checkout.stripe.com/' not in text


def test_construction_closeout_binders_page_contract():
    text = CONSTRUCTION_PAGE.read_text(encoding="utf-8")
    assert "Construction Closeout Binders" in text
    assert "$249" in text
    assert "$499" in text
    assert "per year" in text
    assert "v1.0.2" in text
    assert "ap-multitool-v1.0.2-windows-x64.exe" in text
    assert "APMultitool_Setup_v1.0.2.dmg" in text
    assert ".DAT" in text
    assert ".OPT" in text
    assert "zero-upload local processing" in text.lower()
    assert "signed sha-256 receipts" in text.lower()
    assert "checkout-links.js" in text
    assert 'id="btn-construction-standard"' in text
    assert 'id="btn-construction-desk"' in text
    assert REQUIRED_ATTRIBUTION in text
    assert 'href="/terms.html"' in text
    assert 'href="/privacy.html"' in text
    assert 'href="https://buy.stripe.com/' not in text
    assert 'href="https://checkout.stripe.com/' not in text


def test_checkout_links_wires_vertical_constants_with_verified_urls():
    text = CHECKOUT_JS.read_text(encoding="utf-8")
    assert_clean_prose(text, check_parentheticals=False)
    assert "insuranceClaimPackets:" in text
    assert "constructionCloseoutBinders:" in text
    assert "btn-insurance-standard" in text
    assert "btn-insurance-desk" in text
    assert "btn-construction-standard" in text
    assert "btn-construction-desk" in text
    assert 'standardUrl: "https://buy.stripe.com/9B628t5KYbeJ8ePb5FejK02"' in text
    assert 'deskUrl: "https://buy.stripe.com/00w7sN8Xa6Yt66HgpZejK03"' in text
    assert 'standardUrl: "https://buy.stripe.com/14A7sN8Xa82xamX2z9ejK04"' in text
    assert 'deskUrl: "https://buy.stripe.com/cNibJ3fly3Mh2UvflVejK05"' in text
    assert 'standardPriceId: "price_1UtCg4PVFewIXhzNU2TVugjZ"' in text
    assert 'deskPriceId: "price_1UtCg4PVFewIXhzNIrfOQ7Mn"' in text
    assert 'standardPriceId: "price_1UtCg5PVFewIXhzNXdCQ7NgC"' in text
    assert 'deskPriceId: "price_1UtCg5PVFewIXhzNFxeWQzlk"' in text
    assert '"buy.stripe.com": true' in text
    assert "function confirmedUrl(" in text
    # Existing verified live Stripe URLs remain intact for Seat and Firm Pack.
    assert "https://buy.stripe.com/8x2eVfehu4Ql0Mn6PpejK00" in text
    assert "https://buy.stripe.com/dRm6oJa1e3Mh52DddNejK01" in text
    assert 'author: "Alan Woodyard"' in text
    assert REQUIRED_ATTRIBUTION in text


def test_styles_include_vertical_landing_classes():
    text = STYLES_CSS.read_text(encoding="utf-8")
    assert ".vertical-hero" in text
    assert ".workflow-grid" in text
    assert ".boundary-note" in text
    assert "\u2014" not in text
    assert "\u2013" not in text
