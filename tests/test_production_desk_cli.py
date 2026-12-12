"""CLI production desk flags, JSON reports, and CSV manifests.

Author: Alan Woodyard.
"""

import base64
import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

pytestmark = [pytest.mark.cli, pytest.mark.core]


def run_cli(args: list[str]) -> subprocess.CompletedProcess:
    cli_path = Path(__file__).parent.parent / "apps" / "cli" / "src" / "ap_cli" / "main.py"
    env = os.environ.copy()
    root_src = str(Path(__file__).parent.parent / "packages" / "ap-core" / "src")
    env["PYTHONPATH"] = root_src + os.pathsep + env.get("PYTHONPATH", "")
    return subprocess.run(
        [sys.executable, str(cli_path), *args],
        capture_output=True,
        text=True,
        env=env,
    )

EVAL_KEY = (
    "PMRGK-6DQEI-5CEMR-QGI3S-2MJRF-UYDCI-RMEJU-WC5BC-HIRDE-MBSGY-WTCMJ-NGAYS-"
    "ELBCO-NSWC5-BCHIR-ECTCQ-JBAS2-MBREI-WCE5D-ZOBSS-EORCO-RZGSY-LMEIW-CE5RC-"
    "HIYX2-LUJ2E-PZ5O3-VFVKT-GKYXW-4D322-52S7T-QC3VD-KSEDV-PNNFQ-KPBPC-WCFN2-"
    "OA5AL-ZDGY2-YAW7J-PZ2AY-F2JFY-JSPXU-DIISX-YDWZX-PC2UW-ZBQY"
)


def _blank_pdf(path: Path) -> None:
    from pypdf import PdfWriter

    writer = PdfWriter()
    writer.add_blank_page(width=612, height=792)
    with path.open("wb") as handle:
        writer.write(handle)


def _force_local_desk():
    previous = os.environ.get("AP_PRODUCTION_DESK_BIN")
    os.environ["AP_PRODUCTION_DESK_BIN"] = str(Path("missing-production-desk.exe"))
    return previous


def _restore_desk(previous):
    if previous is None:
        os.environ.pop("AP_PRODUCTION_DESK_BIN", None)
    else:
        os.environ["AP_PRODUCTION_DESK_BIN"] = previous


def test_desk_help_lists_rust_flags():
    for command in ("scrub", "preflight", "ocr", "redact", "bates"):
        res = run_cli([command, "--help"])
        assert res.returncode == 0
        assert "--key" in res.stdout
        assert "--input" in res.stdout


def test_scrub_rejects_bad_key(tmp_path):
    source = tmp_path / "in.pdf"
    _blank_pdf(source)
    previous = _force_local_desk()
    try:
        res = run_cli(
            [
                "scrub",
                "--key",
                "not-a-key",
                "--input",
                str(source),
                "--output",
                str(tmp_path / "out.pdf"),
            ]
        )
    finally:
        _restore_desk(previous)
    assert res.returncode == 1
    assert "License key is not valid." in res.stderr


def test_local_desk_writes_json_and_csv(tmp_path):
    source = tmp_path / "in.pdf"
    _blank_pdf(source)
    report = tmp_path / "scrub.json"
    stamped = tmp_path / "stamped.pdf"
    manifest = tmp_path / "index.json"
    previous = _force_local_desk()
    try:
        scrub = run_cli(
            [
                "scrub",
                "--key",
                EVAL_KEY,
                "--input",
                str(source),
                "--output",
                str(tmp_path / "clean.pdf"),
                "--report",
                str(report),
            ]
        )
        bates = run_cli(
            [
                "bates",
                "--key",
                EVAL_KEY,
                "--input",
                str(source),
                "--output",
                str(stamped),
                "--prefix",
                "PROD",
                "--start",
                "7",
                "--padding",
                "4",
                "--manifest",
                str(manifest),
            ]
        )
    finally:
        _restore_desk(previous)
    assert scrub.returncode == 0, scrub.stderr
    body = json.loads(report.read_text(encoding="utf-8"))
    assert set(body) == {"input_sha256", "output_sha256", "stripped_fields", "summary"}
    assert len(body["input_sha256"]) == 64
    assert len(body["output_sha256"]) == 64
    assert "Metadata scrubber report" in body["summary"]
    assert bates.returncode == 0, bates.stderr
    manifest_body = json.loads(manifest.read_text(encoding="utf-8"))
    assert manifest_body["prefix"] == "PROD"
    assert manifest_body["start_number"] == 7
    assert manifest_body["padding"] == 4
    assert manifest_body["rows"][0]["bates_start"] == "PROD0007"
    assert len(manifest_body["manifest_sha256"]) == 64
    csv_text = manifest.with_suffix(".csv").read_text(encoding="utf-8")
    assert "source_name,output_path,output_name" in csv_text
    assert "PROD0007" in csv_text


def _doctor_body(res: subprocess.CompletedProcess) -> dict:
    assert res.returncode == 0, res.stderr
    assert "License required" not in res.stdout
    assert "License required" not in res.stderr
    return json.loads(res.stdout)


def test_doctor_help_lists_key_flag():
    res = run_cli(["doctor", "--help"])
    assert res.returncode == 0
    assert "--key" in res.stdout
    assert "\u2014" not in res.stdout


def test_doctor_without_key_is_deterministic_json():
    previous = _force_local_desk()
    try:
        first = run_cli(["doctor"])
        second = run_cli(["doctor"])
    finally:
        _restore_desk(previous)
    body = _doctor_body(first)
    assert body == {
        "edition": None,
        "expires_at_iso": None,
        "license_valid": False,
        "rust_production_desk_available": False,
        "seats": None,
        "tier": None,
        "version": "1.0.1",
    }
    assert first.stdout == second.stdout
    assert EVAL_KEY not in first.stdout
    assert "PRIVATE" not in first.stdout.upper()


def test_doctor_accepts_key_token_and_key_file(tmp_path):
    from ap_core.production_desk import validate_offline_key

    claims = validate_offline_key(EVAL_KEY)
    key_file = tmp_path / "license.txt"
    key_file.write_text(EVAL_KEY + "\n", encoding="utf-8")
    desk = tmp_path / "ap-desktop-slint.exe"
    desk.write_bytes(b"not-a-real-binary")
    previous = _force_local_desk()
    try:
        token = run_cli(["doctor", "--key", EVAL_KEY])
        from_file = run_cli(["doctor", "--key", str(key_file)])
        os.environ["AP_PRODUCTION_DESK_BIN"] = str(desk)
        with_desk = run_cli(["doctor", "--key", EVAL_KEY])
    finally:
        _restore_desk(previous)
    token_body = _doctor_body(token)
    file_body = _doctor_body(from_file)
    desk_body = _doctor_body(with_desk)
    expected = {
        "edition": "seat",
        "expires_at_iso": claims["exp"],
        "license_valid": True,
        "rust_production_desk_available": False,
        "seats": 1,
        "tier": claims["type"],
        "version": "1.0.1",
    }
    assert token_body == expected
    assert file_body == expected
    assert desk_body["rust_production_desk_available"] is True
    assert desk_body["license_valid"] is True
    assert token.stdout == from_file.stdout
    for res in (token, from_file, with_desk):
        assert EVAL_KEY not in res.stdout
        assert EVAL_KEY not in res.stderr
        assert claims["seat"] not in res.stdout
        assert claims["seat"] not in res.stderr


def _worker_key(edition: str, seats: int | None) -> str:
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

    seed = bytes.fromhex(
        "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60"
    )
    license_id = "cs_test_FIRM" if edition == "firm" else "cs_test_SEAT"
    payload = {
        "edition": edition,
        "license_id": license_id,
        "lifetime": True,
        "product": "ap-multitool",
        "sku": "ap-multitool",
        "tier": "Commercial",
    }
    if seats is not None:
        payload["seats"] = seats
    raw = json.dumps(payload, separators=(",", ":")).encode("utf-8")
    signature = Ed25519PrivateKey.from_private_bytes(seed).sign(raw)
    return base64.b64encode(raw + signature).decode("ascii")


def test_doctor_reports_firm_pack_and_default_seat():
    firm = _worker_key("firm", 10)
    seat = _worker_key("seat", None)
    previous = _force_local_desk()
    try:
        firm_res = run_cli(["doctor", "--key", firm])
        seat_res = run_cli(["doctor", "--key", seat])
    finally:
        _restore_desk(previous)
    firm_body = _doctor_body(firm_res)
    seat_body = _doctor_body(seat_res)
    assert firm_body["edition"] == "firm"
    assert firm_body["seats"] == 10
    assert firm_body["license_valid"] is True
    assert firm_body["tier"] == "commercial"
    assert firm_body["expires_at_iso"] is None
    assert seat_body["edition"] == "seat"
    assert seat_body["seats"] == 1
    assert seat_body["license_valid"] is True
    assert firm not in firm_res.stdout
    assert seat not in seat_res.stdout


def test_long_key_text_survives_a_path_lookup_error(monkeypatch):
    from ap_core import production_desk as desk

    def too_long(self):
        raise OSError(36, "File name too long")

    monkeypatch.setattr(desk.Path, "is_file", too_long)
    assert desk._key_text_from_argument(EVAL_KEY) == EVAL_KEY


def test_doctor_rejects_bad_key_without_echo(tmp_path):
    secret = "not-a-key"
    blob = tmp_path / "notes.txt"
    blob.write_text(f"comment\n{secret}\n", encoding="utf-8")
    huge = tmp_path / "huge.txt"
    marker = "SECRET-MARKER-DO-NOT-PRINT"
    huge.write_text(marker * 80, encoding="utf-8")
    previous = _force_local_desk()
    try:
        bad = run_cli(["doctor", "--key", secret])
        notes = run_cli(["doctor", "--key", str(blob)])
        oversized = run_cli(["doctor", "--key", str(huge)])
    finally:
        _restore_desk(previous)
    for res in (bad, notes, oversized):
        body = _doctor_body(res)
        assert body["license_valid"] is False
        assert body["tier"] is None
        assert body["edition"] is None
        assert body["seats"] is None
        assert body["expires_at_iso"] is None
        assert secret not in res.stdout
        assert secret not in res.stderr
        assert marker not in res.stdout
        assert marker not in res.stderr


def test_portal_headers_and_purchase_links():
    root = Path(__file__).resolve().parents[1]
    headers = (root / "web" / "portal" / "_headers").read_text(encoding="utf-8")
    portal = (root / "web" / "portal" / "index.html").read_text(encoding="utf-8")
    assert "X-Content-Type-Options: nosniff" in headers
    assert "X-Frame-Options: DENY" in headers
    assert "script-src 'self'" in headers
    assert "style-src 'self'" in headers
    assert "img-src 'self'" in headers
    seat_at = portal.index('id="btn-seat-purchase"')
    firm_at = portal.index('id="btn-firm-pack"')
    seat_chunk = portal[seat_at:firm_at]
    firm_chunk = portal[firm_at:portal.index("</section>", firm_at)]
    footer = portal[portal.index("<footer>"):]
    for chunk in (seat_chunk, firm_chunk, footer):
        assert 'href="/terms.html"' in chunk
        assert 'href="/privacy.html"' in chunk
