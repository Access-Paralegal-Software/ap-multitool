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
    expected = {
        "scrub": ("--output", "--report"),
        "preflight": ("--report",),
        "ocr": ("--output", "--text", "--report"),
        "redact": ("--output", "--cert", "--reason", "--box", "--report"),
        "bates": ("--output", "--prefix", "--start", "--padding", "--suffix", "--pages", "--source", "--manifest"),
    }
    for command, flags in expected.items():
        res = run_cli([command, "--help"])
        assert res.returncode == 0, res.stderr
        assert "--key" in res.stdout
        assert "--input" in res.stdout
        for flag in flags:
            assert flag in res.stdout
        assert "\u2014" not in res.stdout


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


def _sha256_file(path: Path) -> str:
    import hashlib

    return hashlib.sha256(path.read_bytes()).hexdigest()


def _png_file(path: Path) -> None:
    import struct
    import zlib

    def chunk(tag: bytes, data: bytes) -> bytes:
        return (
            struct.pack(">I", len(data))
            + tag
            + data
            + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
        )

    raw = b"\x00\xff\x00\x00"
    path.write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", 1, 1, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw))
        + chunk(b"IEND", b"")
    )


def _image_pdf(path: Path) -> None:
    from reportlab.pdfgen import canvas

    png = path.with_suffix(".png")
    _png_file(png)
    drawing = canvas.Canvas(str(path), pagesize=(612, 792))
    drawing.drawImage(str(png), 100, 100, 80, 80, mask="auto")
    drawing.save()


def _labeled_pdf(path: Path) -> None:
    from reportlab.pdfgen import canvas

    drawing = canvas.Canvas(str(path), pagesize=(612, 792))
    drawing.setFont("Helvetica", 12)
    drawing.drawString(72, 700, "KEEP-THIS")
    drawing.drawString(72, 100, "SECRET-TOKEN")
    drawing.save()


def _run_twice(args: list[str]) -> tuple[subprocess.CompletedProcess, subprocess.CompletedProcess]:
    first = run_cli(args)
    second = run_cli(args)
    return first, second


def test_bad_keys_write_no_desk_output(tmp_path):
    source = tmp_path / "in.pdf"
    _blank_pdf(source)
    jobs = [
        ["scrub", "--output", str(tmp_path / "scrub.pdf"), "--report", str(tmp_path / "scrub.json")],
        [
            "bates",
            "--output",
            str(tmp_path / "stamp.pdf"),
            "--prefix",
            "PROD",
            "--start",
            "1",
            "--padding",
            "4",
            "--manifest",
            str(tmp_path / "index.json"),
        ],
        ["preflight", "--report", str(tmp_path / "preflight.json")],
        ["ocr", "--output", str(tmp_path / "ocr.pdf"), "--report", str(tmp_path / "ocr.json")],
        [
            "redact",
            "--output",
            str(tmp_path / "redact.pdf"),
            "--cert",
            str(tmp_path / "cert.pdf"),
            "--reason",
            "Privilege",
            "--box",
            "1,10,10,20,20",
            "--report",
            str(tmp_path / "redact.json"),
        ],
    ]
    previous = _force_local_desk()
    try:
        for job in jobs:
            res = run_cli([job[0], "--key", "not-a-key", "--input", str(source), *job[1:]])
            assert res.returncode == 1, res.stderr
            assert "License key is not valid." in res.stderr
            assert "not-a-key" not in res.stdout
    finally:
        _restore_desk(previous)
    for path in tmp_path.iterdir():
        assert path.name == "in.pdf"


def test_unknown_module_is_rejected():
    from ap_core.production_desk import DeskError, require_module

    try:
        require_module(EVAL_KEY, "not_a_module")
    except DeskError as exc:
        assert exc.kind == "Entitlement"
        assert "not_a_module" in exc.message
    else:
        raise AssertionError("unknown module was accepted")


def test_four_operations_match_reports_and_digests(tmp_path):
    source = tmp_path / "in.pdf"
    _blank_pdf(source)
    image = tmp_path / "scan.pdf"
    _image_pdf(image)
    labeled = tmp_path / "labeled.pdf"
    _labeled_pdf(labeled)
    previous = _force_local_desk()
    try:
        scrub_out = tmp_path / "scrub.pdf"
        scrub_report = tmp_path / "scrub.json"
        scrub_args = [
            "scrub",
            "--key",
            EVAL_KEY,
            "--input",
            str(source),
            "--output",
            str(scrub_out),
            "--report",
            str(scrub_report),
        ]
        first, second = _run_twice(scrub_args)
        assert first.returncode == 0, first.stderr
        assert second.returncode == 0, second.stderr
        scrub = json.loads(scrub_report.read_text(encoding="utf-8"))
        assert set(scrub) == {"input_sha256", "output_sha256", "stripped_fields", "summary"}
        assert scrub["input_sha256"] == _sha256_file(source)
        assert scrub["output_sha256"] == _sha256_file(scrub_out)
        assert first.stdout == second.stdout

        stamp_out = tmp_path / "stamp.pdf"
        manifest = tmp_path / "index.json"
        stamp_args = [
            "bates",
            "--key",
            EVAL_KEY,
            "--input",
            str(source),
            "--output",
            str(stamp_out),
            "--prefix",
            "PROD",
            "--start",
            "7",
            "--padding",
            "4",
            "--manifest",
            str(manifest),
        ]
        stamped, stamped_again = _run_twice(stamp_args)
        assert stamped.returncode == 0, stamped.stderr
        assert stamped_again.returncode == 0, stamped_again.stderr
        manifest_body = json.loads(manifest.read_text(encoding="utf-8"))
        row = manifest_body["rows"][0]
        assert row["input_sha256"] == _sha256_file(source)
        assert row["output_sha256"] == _sha256_file(stamp_out)
        assert stamped.stdout == stamped_again.stdout
        assert len(manifest_body["manifest_sha256"]) == 64

        preflight_report = tmp_path / "preflight.json"
        preflight_args = [
            "preflight",
            "--key",
            EVAL_KEY,
            "--input",
            str(source),
            "--report",
            str(preflight_report),
        ]
        preflight, preflight_again = _run_twice(preflight_args)
        assert preflight.returncode == 0, preflight.stderr
        assert preflight.stdout == preflight_again.stdout
        preflight_body = json.loads(preflight_report.read_text(encoding="utf-8"))
        assert set(preflight_body) == {
            "document_label",
            "input_sha256",
            "page_count",
            "has_text_layer",
            "needs_ocr",
            "notes",
            "pages",
            "findings",
            "summary",
        }
        assert preflight_body["input_sha256"] == _sha256_file(source)
        assert preflight_body["needs_ocr"] is False
        assert preflight_body["findings"][0]["kind"] == "structure"
        assert preflight_body["findings"][1] == {
            "scope": "document",
            "kind": "encryption",
            "detail": "none",
        }
        assert {item["kind"] for item in preflight_body["findings"]} >= {"structure", "encryption", "page", "font", "margin"}

        image_report = tmp_path / "image-preflight.json"
        image_preflight = run_cli(
            ["preflight", "--key", EVAL_KEY, "--input", str(image), "--report", str(image_report)]
        )
        assert image_preflight.returncode == 0, image_preflight.stderr
        image_body = json.loads(image_report.read_text(encoding="utf-8"))
        assert image_body["needs_ocr"] is True
        assert image_body["pages"][0]["image_count"] >= 1

        ocr_plain = run_cli(
            [
                "ocr",
                "--key",
                EVAL_KEY,
                "--input",
                str(source),
                "--output",
                str(tmp_path / "ocr-plain.pdf"),
                "--report",
                str(tmp_path / "ocr-plain.json"),
            ]
        )
        assert ocr_plain.returncode == 0, ocr_plain.stderr
        plain_body = json.loads((tmp_path / "ocr-plain.json").read_text(encoding="utf-8"))
        assert plain_body["pages_recognized"] == 0
        assert plain_body["output_sha256"] == _sha256_file(tmp_path / "ocr-plain.pdf")
        assert plain_body["output_sha256"] == plain_body["input_sha256"]
        assert plain_body["network_calls"] == 0
        assert plain_body["engine_name"] == "local"
        assert plain_body["engine_mode"] == "offline"

        refused = run_cli(
            [
                "ocr",
                "--key",
                EVAL_KEY,
                "--input",
                str(source),
                "--output",
                str(tmp_path / "ocr-refused.pdf"),
                "--text",
                "1:Hello",
            ]
        )
        assert refused.returncode == 1
        assert "does not need OCR" in refused.stderr
        assert not (tmp_path / "ocr-refused.pdf").exists()

        ocr_out = tmp_path / "ocr.pdf"
        ocr_report = tmp_path / "ocr.json"
        ocr_args = [
            "ocr",
            "--key",
            EVAL_KEY,
            "--input",
            str(image),
            "--output",
            str(ocr_out),
            "--text",
            "1:Hello",
            "--report",
            str(ocr_report),
        ]
        ocr, ocr_again = _run_twice(ocr_args)
        assert ocr.returncode == 0, ocr.stderr
        assert ocr.stdout == ocr_again.stdout
        ocr_body = json.loads(ocr_report.read_text(encoding="utf-8"))
        assert set(ocr_body) == {
            "input_sha256",
            "output_sha256",
            "pages_recognized",
            "text_char_count",
            "extracted_text",
            "engine_name",
            "engine_mode",
            "network_calls",
            "detail",
        }
        assert ocr_body["input_sha256"] == _sha256_file(image)
        assert ocr_body["output_sha256"] == _sha256_file(ocr_out)
        assert ocr_body["pages_recognized"] == 1
        assert ocr_body["extracted_text"] == "Hello"
        assert ocr_body["text_char_count"] == 5

        redact_out = tmp_path / "redact.pdf"
        cert = tmp_path / "cert.pdf"
        redact_report = tmp_path / "redact.json"
        redact_args = [
            "redact",
            "--key",
            EVAL_KEY,
            "--input",
            str(labeled),
            "--output",
            str(redact_out),
            "--cert",
            str(cert),
            "--reason",
            "Privilege",
            "--box",
            "1,60,80,220,50",
            "--report",
            str(redact_report),
        ]
        redacted, redacted_again = _run_twice(redact_args)
        assert redacted.returncode == 0, redacted.stderr
        assert redacted.stdout == redacted_again.stdout
        attestation = json.loads(redact_report.read_text(encoding="utf-8"))
        assert set(attestation) == {"payload", "signature_hex"}
        payload = attestation["payload"]
        assert set(payload) == {
            "algorithm",
            "seat",
            "input_sha256",
            "output_sha256",
            "redaction_count",
            "box_pages",
            "reason",
            "boxes",
        }
        assert payload["algorithm"] == "Ed25519"
        assert payload["input_sha256"] == _sha256_file(labeled)
        assert payload["output_sha256"] == _sha256_file(redact_out)
        assert payload["reason"] == "Privilege"
        from ap_core.production_desk import verify_certificate_pdf

        verified = verify_certificate_pdf(cert.read_bytes(), redact_out.read_bytes())
        assert verified["detail"] == "Signature matches."
        assert verified["signature_checked"] is True
        import pikepdf

        shown = []
        with pikepdf.open(redact_out) as pdf:
            for instruction in pikepdf.parse_content_stream(pdf.pages[0]):
                for operand in instruction.operands:
                    if isinstance(operand, pikepdf.String):
                        shown.append(bytes(operand))
        blob = b"".join(shown)
        assert b"SECRET-TOKEN" not in blob
        assert b"KEEP-THIS" in blob
        tampered = verify_certificate_pdf(cert.read_bytes(), b"not-the-file")
        assert tampered["detail"] == "Redacted file hash does not match the certificate."
    finally:
        _restore_desk(previous)


def test_binary_route_forwards_desk_flags(tmp_path, monkeypatch):
    from argparse import Namespace

    from ap_core import production_desk as desk

    binary = tmp_path / "ap-desktop-slint.exe"
    binary.write_bytes(b"MZ")
    calls = []

    def fake_run(cmd):
        calls.append(list(cmd))
        return Namespace(returncode=0)

    monkeypatch.setenv("AP_PRODUCTION_DESK_BIN", str(binary))
    monkeypatch.setattr(desk.subprocess, "run", fake_run)
    args = Namespace(
        operation="redact",
        key=EVAL_KEY,
        input="in.pdf",
        output_file="out.pdf",
        report="report.json",
        cert="cert.pdf",
        reason="Privilege",
        box=["1,10,20,30,40"],
        text=None,
        prefix="",
        padding=4,
        start=None,
        suffix=None,
        pages=None,
        source=None,
        manifest=None,
    )
    assert desk.run_namespace(args) == 0
    cmd = calls[0]
    assert Path(cmd[0]) == binary
    assert cmd[1:3] == ["production-desk", "redact"]
    assert "--key" in cmd and "--box" in cmd and "--cert" in cmd and "--report" in cmd
    assert EVAL_KEY in cmd


def _concordance_dat(rows: list[list[str]]) -> bytes:
    lines = []
    for row in rows:
        fields = []
        for field in row:
            escaped = field.replace("\u00fe", "\u00fe\u00fe")
            fields.append("\u00fe" + escaped + "\u00fe")
        lines.append("\u0014".join(fields) + "\u00ae\r\n")
    return "".join(lines).encode("utf-8")


def test_loadfile_help_lists_rust_flags():
    expected = {
        "validate": ("--dat", "--opt", "--root", "--report"),
        "convert": ("--dat", "--format", "--out"),
        "emit": ("--manifest", "--volume", "--out-dat", "--out-opt", "--key"),
    }
    top = run_cli(["loadfile", "--help"])
    assert top.returncode == 0, top.stderr
    for command in expected:
        assert command in top.stdout
    for command, flags in expected.items():
        res = run_cli(["loadfile", command, "--help"])
        assert res.returncode == 0, res.stderr
        for flag in flags:
            assert flag in res.stdout
        assert "\u2014" not in res.stdout


def test_loadfile_validate_and_convert(tmp_path):
    dat_path = tmp_path / "VOL001.dat"
    dat_path.write_bytes(
        _concordance_dat(
            [
                ["BEGDOC", "ENDDOC", "NOTE"],
                ["ABC001", "ABC001", "He said \"hold\""],
                ["ABC002", "ABC002", "plain, value"],
            ]
        )
    )
    report = tmp_path / "loadfile.json"
    jsonl_path = tmp_path / "VOL001.jsonl"
    csv_path = tmp_path / "VOL001.csv"
    previous = _force_local_desk()
    try:
        validated = run_cli(
            ["loadfile", "validate", "--dat", str(dat_path), "--report", str(report)]
        )
        jsonl = run_cli(
            [
                "loadfile",
                "convert",
                "--dat",
                str(dat_path),
                "--format",
                "jsonl",
                "--out",
                str(jsonl_path),
            ]
        )
        csv_out = run_cli(
            [
                "loadfile",
                "convert",
                "--dat",
                str(dat_path),
                "--format",
                "csv",
                "--out",
                str(csv_path),
            ]
        )
    finally:
        _restore_desk(previous)
    assert validated.returncode == 0, validated.stderr
    assert "Load file validation passed." in validated.stdout
    body = json.loads(report.read_text(encoding="utf-8"))
    assert body["ok"] is True
    assert body["dat_rows"] == 2
    assert body["opt_rows"] == 0
    assert body["issues"] == []
    assert jsonl.returncode == 0, jsonl.stderr
    jsonl_rows = [
        json.loads(line)
        for line in jsonl_path.read_text(encoding="utf-8").splitlines()
        if line
    ]
    assert jsonl_rows[0]["BEGDOC"] == "ABC001"
    assert jsonl_rows[0]["NOTE"] == 'He said "hold"'
    assert csv_out.returncode == 0, csv_out.stderr
    csv_text = csv_path.read_text(encoding="utf-8")
    assert "BEGDOC,ENDDOC,NOTE" in csv_text
    assert '"He said ""hold"""' in csv_text
    assert '"plain, value"' in csv_text


def test_loadfile_emit_valid_key_and_invalid_key(tmp_path):
    source = tmp_path / "in.pdf"
    _blank_pdf(source)
    stamped = tmp_path / "stamped.pdf"
    manifest = tmp_path / "index.json"
    dat_path = tmp_path / "VOL001.dat"
    opt_path = tmp_path / "VOL001.opt"
    bad_dat = tmp_path / "bad.dat"
    bad_opt = tmp_path / "bad.opt"
    previous = _force_local_desk()
    try:
        stamped_res = run_cli(
            [
                "bates",
                "--key",
                EVAL_KEY,
                "--input",
                str(source),
                "--output",
                str(stamped),
                "--prefix",
                "ABC",
                "--start",
                "1",
                "--padding",
                "3",
                "--manifest",
                str(manifest),
            ]
        )
        denied = run_cli(
            [
                "loadfile",
                "emit",
                "--manifest",
                str(manifest),
                "--volume",
                "VOL001",
                "--out-dat",
                str(bad_dat),
                "--out-opt",
                str(bad_opt),
                "--key",
                "not-a-key",
            ]
        )
        emitted = run_cli(
            [
                "loadfile",
                "emit",
                "--manifest",
                str(manifest),
                "--volume",
                "VOL001",
                "--out-dat",
                str(dat_path),
                "--out-opt",
                str(opt_path),
                "--key",
                EVAL_KEY,
            ]
        )
    finally:
        _restore_desk(previous)
    assert stamped_res.returncode == 0, stamped_res.stderr
    assert denied.returncode == 1
    assert "License key is not valid." in denied.stderr
    assert "not-a-key" not in denied.stdout
    assert not bad_dat.exists()
    assert not bad_opt.exists()
    assert emitted.returncode == 0, emitted.stderr
    assert dat_path.exists()
    assert opt_path.exists()
    dat_bytes = dat_path.read_bytes()
    assert b"\x14" in dat_bytes
    assert "ABC001" in dat_bytes.decode("latin-1")
    opt_text = opt_path.read_text(encoding="utf-8")
    assert opt_text.startswith("ABC001,VOL001,IMAGES/ABC001.tif,Y,,,1")


def test_loadfile_binary_route_forwards_flags(tmp_path, monkeypatch):
    from argparse import Namespace

    from ap_core import production_desk as desk

    binary = tmp_path / "ap-desktop-slint.exe"
    binary.write_bytes(b"MZ")
    calls = []

    def fake_run(cmd):
        calls.append(list(cmd))
        return Namespace(returncode=0)

    monkeypatch.setenv("AP_PRODUCTION_DESK_BIN", str(binary))
    monkeypatch.setattr(desk.subprocess, "run", fake_run)
    args = Namespace(
        loadfile_command="emit",
        manifest="index.json",
        volume="VOL001",
        out_dat="VOL001.dat",
        out_opt="VOL001.opt",
        key=EVAL_KEY,
    )
    assert desk.run_loadfile(args) == 0
    cmd = calls[0]
    assert Path(cmd[0]) == binary
    assert cmd[1:4] == ["production-desk", "loadfile", "emit"]
    assert "--manifest" in cmd and "--volume" in cmd
    assert "--out-dat" in cmd and "--out-opt" in cmd and "--key" in cmd
    assert EVAL_KEY in cmd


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
