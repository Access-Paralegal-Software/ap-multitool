"""CLI production desk flags, JSON reports, and CSV manifests.

Author: Alan Woodyard.
"""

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
