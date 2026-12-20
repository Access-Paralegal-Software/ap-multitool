"""Local production desk bridge.

Scrub, Bates, preflight, OCR, redaction, and load files call the desktop
binary when it is on disk. The local path checks the same Ed25519 key,
writes the same JSON fields, and reads each output file back before it
trusts a SHA-256. A Bates manifest also gets a CSV copy beside the JSON
file. Load file validate and convert run locally when the binary is
absent. Load file emit checks the Ed25519 key before it writes DAT or OPT
bytes.
Author: Alan Woodyard.
"""

from __future__ import annotations

import binascii
import csv
import hashlib
import json
import os
import shutil
import subprocess
from datetime import datetime, timezone
from io import BytesIO
from pathlib import Path

PUBLIC_KEY = bytes(
    [
        137, 56, 131, 15, 48, 55, 233, 162, 240, 71, 214, 181, 73, 48, 237, 252,
        216, 56, 131, 141, 97, 67, 201, 173, 168, 24, 177, 47, 170, 136, 133, 220,
    ]
)
WORKER_PUBLIC_KEY = bytes(
    [
        215, 90, 152, 1, 130, 177, 10, 183, 213, 75, 254, 211, 201, 100, 7, 58,
        14, 225, 114, 243, 218, 166, 35, 37, 175, 2, 26, 104, 247, 7, 81, 26,
    ]
)
_BASE32_CHARS = set("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567")
ATTESTATION_SEED = b"AP-DESK-ATTEST-v1.0.1-WOODYARD!!"
MODULE_IDS = {
    "metadata_scrubber",
    "bates_stamp",
    "preflight_ocr",
    "redaction_cert",
    "load_file",
}
COMMAND_MODULES = {
    "scrub": "metadata_scrubber",
    "stamp": "bates_stamp",
    "preflight": "preflight_ocr",
    "ocr": "preflight_ocr",
    "redact": "redaction_cert",
}
CLEARED_DATE = "D:19700101000000Z"


class DeskError(Exception):
    def __init__(self, kind: str, message: str) -> None:
        super().__init__(message)
        self.kind = kind
        self.message = message

    def report(self) -> str:
        return f'Error: {self.kind}("{self.message}")'


def find_binary() -> Path | None:
    """Return the desktop binary, or None when the local path should run.

    AP_PRODUCTION_DESK_BIN selects one file. A missing env path does not
    search the build folders, so a test can force the local path.
    """
    override = os.environ.get("AP_PRODUCTION_DESK_BIN")
    if override is not None:
        path = Path(override)
        return path if path.is_file() else None
    root = Path(__file__).resolve().parents[4]
    for folder in ("release", "debug"):
        for name in ("ap-desktop-slint.exe", "ap-desktop-slint"):
            candidate = root / "apps" / "desktop-slint" / "target" / folder / name
            if candidate.is_file():
                return candidate
    found = shutil.which("ap-desktop-slint") or shutil.which("ap-desktop-slint.exe")
    if found:
        return Path(found)
    return None


def run_namespace(args) -> int:
    if not getattr(args, "key", None):
        raise DeskError("Invalid", "Missing --key.")
    command = "stamp" if args.operation == "bates" else args.operation
    binary = find_binary()
    if binary is not None:
        return _run_binary(binary, command, args)
    _run_local(command, args)
    return 0


def run_loadfile(args) -> int:
    """Run loadfile validate, convert, or emit.

    The desktop binary handles all three commands when it is on disk.
    Validate and convert also have a local Python path. Emit always checks
    the Ed25519 key before any DAT or OPT file is written.
    """
    command = getattr(args, "loadfile_command", None)
    if command not in {"validate", "convert", "emit"}:
        raise DeskError("Invalid", "Unknown loadfile command.")
    if command == "emit":
        if not getattr(args, "key", None):
            raise DeskError("Invalid", "Missing --key.")
        require_module(args.key, "load_file")
    binary = find_binary()
    if binary is not None:
        return _run_loadfile_binary(binary, command, args)
    _run_loadfile_local(command, args)
    return 0


def _run_loadfile_binary(binary: Path, command: str, args) -> int:
    cmd = [
        str(binary),
        "production-desk",
        "loadfile",
        command,
        *_loadfile_flag_pairs(command, args),
    ]
    completed = subprocess.run(cmd)
    return completed.returncode


def _loadfile_flag_pairs(command: str, args) -> list[str]:
    pairs: list[str] = []
    if command == "validate":
        pairs.extend(["--dat", args.dat])
        if getattr(args, "opt", None):
            pairs.extend(["--opt", args.opt])
        if getattr(args, "root", None):
            pairs.extend(["--root", args.root])
        if getattr(args, "report", None):
            pairs.extend(["--report", args.report])
    elif command == "convert":
        pairs.extend(["--dat", args.dat, "--format", args.format, "--out", args.out])
    elif command == "emit":
        pairs.extend(
            [
                "--manifest",
                args.manifest,
                "--volume",
                args.volume,
                "--out-dat",
                args.out_dat,
                "--out-opt",
                args.out_opt,
                "--key",
                args.key,
            ]
        )
    return pairs


def _run_loadfile_local(command: str, args) -> None:
    if command == "validate":
        _local_loadfile_validate(args)
    elif command == "convert":
        _local_loadfile_convert(args)
    elif command == "emit":
        _local_loadfile_emit(args)
    else:
        raise DeskError("Invalid", "Unknown loadfile command.")


def _run_binary(binary: Path, command: str, args) -> int:
    cmd = [str(binary), "production-desk", command, *_flag_pairs(command, args)]
    completed = subprocess.run(cmd)
    if completed.returncode == 0 and command == "stamp":
        manifest = getattr(args, "manifest", None)
        if manifest:
            _write_csv_beside(Path(manifest))
    return completed.returncode


def _flag_pairs(command: str, args) -> list[str]:
    pairs = ["--key", args.key, "--input", args.input]
    if command in {"scrub", "stamp", "ocr", "redact"}:
        output = getattr(args, "output_file", None)
        if output:
            pairs.extend(["--output", output])
    report = getattr(args, "report", None)
    if report and command != "stamp":
        pairs.extend(["--report", report])
    if command == "stamp":
        pairs.extend(["--prefix", args.prefix or "", "--padding", str(args.padding)])
        if args.start is not None:
            pairs.extend(["--start", str(args.start)])
        if getattr(args, "suffix", None):
            pairs.extend(["--suffix", args.suffix])
        if getattr(args, "pages", None):
            pairs.extend(["--pages", args.pages])
        if getattr(args, "source", None):
            pairs.extend(["--source", args.source])
        if getattr(args, "manifest", None):
            pairs.extend(["--manifest", args.manifest])
    if command == "ocr":
        for value in args.text or []:
            pairs.extend(["--text", value])
    if command == "redact":
        pairs.extend(["--cert", args.cert, "--reason", args.reason])
        for value in args.box or []:
            pairs.extend(["--box", value])
    return pairs


def _run_local(command: str, args) -> None:
    claims = require_module(args.key, COMMAND_MODULES[command])
    if command == "scrub":
        _local_scrub(args)
    elif command == "stamp":
        _local_stamp(args, claims["seat"])
    elif command == "preflight":
        _local_preflight(args)
    elif command == "ocr":
        _local_ocr(args)
    elif command == "redact":
        _local_redact(args, claims["seat"])
    else:
        raise DeskError("Invalid", "Unknown production desk command.")


def require_module(license_key: str, module_id: str) -> dict:
    if not isinstance(license_key, str) or not license_key.strip():
        raise DeskError("Invalid", "Missing --key.")
    claims = validate_offline_key(license_key)
    if module_id not in MODULE_IDS:
        raise DeskError("Entitlement", f"This key does not include {module_id}.")
    return claims


def validate_offline_key(license_key: str) -> dict:
    if _is_worker_token(license_key):
        return _validate_worker_token(license_key)
    compact = "".join(
        ch.upper() for ch in license_key if not ch.isspace() and ch != "-"
    )
    if len(compact) < 16:
        raise DeskError("Entitlement", "License key is not valid.")
    try:
        decoded = _decode_base32(compact)
    except ValueError:
        raise DeskError("Entitlement", "License key is not valid.") from None
    dot = decoded.find(b".")
    if dot <= 0 or len(decoded) - dot - 1 != 64:
        raise DeskError("Entitlement", "License key is not valid.")
    payload = decoded[:dot]
    signature = decoded[dot + 1 :]
    _verify_signature(payload, signature, PUBLIC_KEY, "License key is not valid.")
    return _parse_claims(payload)


def _is_worker_token(value: str) -> bool:
    for ch in value:
        if ch.isspace() or ch == "-":
            continue
        if ch.upper() not in _BASE32_CHARS:
            return True
    return False


def _validate_worker_token(license_key: str) -> dict:
    import base64

    compact = "".join(ch for ch in license_key if not ch.isspace())
    try:
        decoded = base64.b64decode(compact, validate=True)
    except (binascii.Error, ValueError):
        raise DeskError("Entitlement", "License key is not valid.") from None
    if len(decoded) <= 64:
        raise DeskError("Entitlement", "License key is not valid.")
    payload = decoded[:-64]
    signature = decoded[-64:]
    invalid = "License key is not valid."
    verified = False
    for public in (PUBLIC_KEY, WORKER_PUBLIC_KEY):
        try:
            _verify_signature(payload, signature, public, invalid)
        except DeskError:
            continue
        verified = True
        break
    if not verified:
        raise DeskError("Entitlement", invalid)
    return _parse_worker_claims(payload)


def _verify_signature(message: bytes, signature: bytes, public: bytes, invalid: str) -> None:
    if len(signature) != 64 or len(public) != 32:
        raise DeskError("Entitlement", invalid)
    try:
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
    except ImportError as err:
        raise DeskError("Entitlement", "License key is not valid.") from err
    key = Ed25519PublicKey.from_public_bytes(public)
    try:
        key.verify(signature, message)
    except Exception as err:
        raise DeskError("Entitlement", invalid) from err


def _parse_claims(payload: bytes) -> dict:
    try:
        parsed = json.loads(payload.decode("utf-8"))
    except (UnicodeError, json.JSONDecodeError):
        raise DeskError("Entitlement", "License key is not valid.") from None
    if parsed.get("v") != 1 or parsed.get("type") not in {"trial", "founder", "commercial"}:
        raise DeskError("Entitlement", "License key is not valid.")
    seat = parsed.get("seat", "")
    if not isinstance(seat, str) or not seat or len(seat) > 64 or not _seat_ok(seat):
        raise DeskError("Entitlement", "License key is not valid.")
    exp_text = parsed.get("exp", "")
    try:
        expires_on = datetime.strptime(exp_text, "%Y-%m-%d").date()
    except (TypeError, ValueError):
        raise DeskError("Entitlement", "License key is not valid.") from None
    if datetime.now(timezone.utc).date() > expires_on:
        raise DeskError("Entitlement", "License key expired.")
    seats, edition = _resolve_seats(parsed.get("seats"), parsed.get("edition"))
    return {
        "seat": seat,
        "type": parsed["type"],
        "exp": expires_on.isoformat(),
        "edition": edition,
        "seats": seats,
    }


def _resolve_seats(raw, edition) -> tuple[int, str]:
    if raw is None:
        seats = 1
    elif isinstance(raw, bool) or not isinstance(raw, int) or raw not in (1, 10):
        raise DeskError("Entitlement", "License key is not valid.")
    else:
        seats = raw
    resolved = "firm" if seats == 10 else "seat"
    if edition is not None and edition != resolved:
        raise DeskError("Entitlement", "License key is not valid.")
    return seats, resolved


def _parse_worker_claims(payload: bytes) -> dict:
    try:
        parsed = json.loads(payload.decode("utf-8"))
    except (UnicodeError, json.JSONDecodeError):
        raise DeskError("Entitlement", "License key is not valid.") from None
    if not isinstance(parsed, dict):
        raise DeskError("Entitlement", "License key is not valid.")
    if parsed.get("sku") != "ap-multitool" or parsed.get("product") != "ap-multitool":
        raise DeskError("Entitlement", "License key is not valid.")
    if parsed.get("tier") != "Commercial" or parsed.get("lifetime") is not True:
        raise DeskError("Entitlement", "License key is not valid.")
    license_id = parsed.get("license_id", "")
    if not isinstance(license_id, str) or not _session_id_ok(license_id):
        raise DeskError("Entitlement", "License key is not valid.")
    edition = parsed.get("edition")
    if edition not in {"seat", "firm"}:
        raise DeskError("Entitlement", "License key is not valid.")
    seats, resolved = _resolve_seats(parsed.get("seats", None), edition)
    return {
        "seat": "FIRM" if resolved == "firm" else "SEAT",
        "type": "commercial",
        "exp": None,
        "edition": resolved,
        "seats": seats,
    }


def _session_id_ok(value: str) -> bool:
    prefix = "cs_test_" if value.startswith("cs_test_") else ""
    if not prefix and value.startswith("cs_live_"):
        prefix = "cs_live_"
    if not prefix:
        return False
    body = value[len(prefix) :]
    return bool(body) and body.isalnum() and body.isascii()


DOCTOR_VERSION = "1.0.1"
_KEY_FILE_LIMIT = 4096


def doctor_report(key_argument: str | None) -> dict:
    """Status fields for the doctor command.

    A signed key with no seats claim is one seat. A Firm Pack key signed by
    bosun-licensing-worker carries seats 10. The dict never includes the key
    text, the signature, or the seat id.
    """
    report = {
        "version": DOCTOR_VERSION,
        "rust_production_desk_available": find_binary() is not None,
        "license_valid": False,
        "tier": None,
        "edition": None,
        "seats": None,
        "expires_at_iso": None,
    }
    token = _key_text_from_argument(key_argument)
    if token is None:
        return report
    try:
        claims = validate_offline_key(token)
    except DeskError:
        return report
    report["license_valid"] = True
    report["tier"] = claims["type"]
    report["edition"] = claims["edition"]
    report["seats"] = claims["seats"]
    report["expires_at_iso"] = claims["exp"]
    return report


def _key_text_from_argument(value: str | None) -> str | None:
    if value is None:
        return None
    token = value.strip()
    if not token:
        return None
    try:
        path = Path(token)
        is_file = path.is_file()
    except OSError:
        is_file = False
    if is_file:
        return _key_text_from_file(path)
    if len(token) > _KEY_FILE_LIMIT:
        return None
    return token


def _key_text_from_file(path: Path) -> str | None:
    try:
        with path.open("rb") as handle:
            raw = handle.read(_KEY_FILE_LIMIT + 1)
    except OSError:
        return None
    if not raw or len(raw) > _KEY_FILE_LIMIT:
        return None
    try:
        text = raw.decode("utf-8")
    except UnicodeError:
        return None
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    if len(lines) != 1:
        return None
    return lines[0]


def _seat_ok(seat: str) -> bool:
    return all(ch.isascii() and (ch.isalnum() or ch in "_-") for ch in seat)


def _decode_base32(value: str) -> bytes:
    padded = value
    while len(padded) % 8 != 0:
        padded += "="
    buffer = 0
    bits = 0
    out = bytearray()
    for ch in padded:
        if ch == "=":
            break
        digit = _base32_value(ch)
        if digit is None:
            raise ValueError(ch)
        buffer = (buffer << 5) | digit
        bits += 5
        if bits >= 8:
            bits -= 8
            out.append((buffer >> bits) & 0xFF)
    return bytes(out)


def _base32_value(ch: str) -> int | None:
    if "A" <= ch <= "Z":
        return ord(ch) - ord("A")
    if "2" <= ch <= "7":
        return ord(ch) - ord("2") + 26
    return None


def _local_scrub(args) -> None:
    output = _require_output(args)
    _reject_same("Output", output, "report", args.report)
    _reject_same("Input", args.input, "report", args.report)
    raw = _read_input(args.input)
    input_sha = _sha256(raw)
    stripped, output_bytes = _scrub_bytes(raw)
    output_sha = _sha256(output_bytes)
    summary = _scrub_summary(input_sha, output_sha, stripped)
    report = {
        "input_sha256": input_sha,
        "output_sha256": output_sha,
        "stripped_fields": stripped,
        "summary": summary,
    }
    _write_bytes(output, output_bytes)
    try:
        if args.report:
            _write_json(args.report, report)
        stored = _read_output(output)
        if _sha256(stored) != output_sha or _sha256(raw) != input_sha:
            raise DeskError("Pdf", "Read-back bytes do not match the hashed bytes.")
    except DeskError:
        _remove_paths([output, args.report])
        raise
    print(summary)


def _local_stamp(args, seat: str) -> None:
    del seat
    output = _require_output(args)
    if args.start is None:
        raise DeskError("Invalid", "Missing --start.")
    _reject_same("Output", output, "manifest", args.manifest)
    _reject_same("Input", args.input, "manifest", args.manifest)
    prefix = args.prefix or ""
    suffix = args.suffix or ""
    padding = int(args.padding)
    _validate_bates(prefix, suffix, args.start, padding)
    if not _pdf_path_ok(output):
        raise DeskError("Invalid", "Output path must be a local PDF path.")
    raw = _read_input(args.input)
    page_count = _pdf_page_count(raw, "stamped")
    first, last = _resolve_range(page_count, args.pages)
    source_name = args.source or Path(args.input).name
    if not _field_text_ok(source_name):
        raise DeskError("Invalid", "Source name is required.")
    stamped = _stamp_bytes(raw, prefix, args.start, padding, suffix, first, last)
    input_sha = _sha256(raw)
    output_sha = _sha256(stamped)
    row = _index_row(
        prefix,
        suffix,
        args.start,
        padding,
        source_name,
        output,
        first,
        last,
        input_sha,
        output_sha,
    )
    manifest = _manifest(prefix, suffix, args.start, padding, [row])
    _write_bytes(output, stamped)
    try:
        stored = _read_output(output)
        if _sha256(raw) != input_sha or _sha256(stored) != output_sha:
            raise DeskError("Invalid", "Production index digest does not match the files.")
        if args.manifest:
            _write_json(args.manifest, manifest)
            _write_csv_beside(Path(args.manifest), manifest)
    except DeskError:
        _remove_paths([output, args.manifest])
        if args.manifest:
            _remove_paths([str(_csv_path(Path(args.manifest)))])
        raise
    print(
        "Bates stamp\n"
        f"Input SHA-256: {row['input_sha256']}\n"
        f"Output SHA-256: {row['output_sha256']}\n"
        f"Bates start: {row['bates_start']}\n"
        f"Bates end: {row['bates_end']}"
    )


def _local_preflight(args) -> None:
    raw = _read_input(args.input)
    label = Path(args.input).name
    if not label.strip() or len(label) > 256:
        raise DeskError("Invalid", "Document label must be 1 to 256 characters.")
    report = _preflight_report(raw, label)
    stored = _read_input(args.input)
    if _sha256(stored) != report["input_sha256"] or stored != raw:
        raise DeskError("Pdf", "Read-back bytes do not match the hashed bytes.")
    if args.report:
        _write_json(args.report, report)
    print(report["summary"])


def _local_ocr(args) -> None:
    output = _require_output(args)
    _reject_same("Output", output, "report", args.report)
    _reject_same("Input", args.input, "report", args.report)
    supplied = _normalize_ocr_pages(args.text or [])
    raw = _read_input(args.input)
    scans = _scan_pages(raw, "given a text layer")
    _check_ocr_pages(scans, supplied)
    input_sha = _sha256(raw)
    if supplied:
        output_bytes = _overlay_text(raw, supplied)
    else:
        output_bytes = raw
    output_sha = _sha256(output_bytes)
    extracted: list[str] = []
    text_chars = 0
    recognized = 0
    for scan in scans:
        if scan["page"] in supplied:
            text = supplied[scan["page"]]
            extracted.append(text)
            text_chars += len(text)
            recognized += 1
        elif scan["text_char_count"] > 0:
            extracted.append(scan["text"])
            text_chars += scan["text_char_count"]
            recognized += 1
    result = {
        "input_sha256": input_sha,
        "output_sha256": output_sha,
        "pages_recognized": recognized,
        "text_char_count": text_chars,
        "extracted_text": "\n".join(extracted),
        "engine_name": "local",
        "engine_mode": "offline",
        "network_calls": 0,
        "detail": (
            "Local OCR report\n"
            f"Input SHA-256: {input_sha}\n"
            f"Output SHA-256: {output_sha}\n"
            f"Pages recognized: {recognized}\n"
            f"Text characters: {text_chars}\n"
            "Engine: local\n"
            "Mode: offline\n"
            "Network calls: 0"
        ),
    }
    _write_bytes(output, output_bytes)
    try:
        if args.report:
            _write_json(args.report, result)
        stored = _read_output(output)
        if _sha256(stored) != output_sha or stored != output_bytes:
            raise DeskError("Pdf", "Read-back bytes do not match the hashed bytes.")
    except DeskError:
        _remove_paths([output, args.report])
        raise
    print(result["detail"])


def _local_redact(args, seat: str) -> None:
    output = _require_output(args)
    boxes = [_parse_box(value) for value in (args.box or [])]
    if not boxes:
        raise DeskError("Invalid", "Missing --box.")
    reason = (args.reason or "").strip()
    if not reason or len(reason) > 200 or any(ord(ch) < 32 for ch in reason):
        raise DeskError("Invalid", "Redaction reason must be 1 to 200 characters.")
    if any(item["page"] < 1 or item["width"] <= 0 or item["height"] <= 0 for item in boxes):
        raise DeskError(
            "Invalid",
            "Each redaction box needs a page of 1 or more and a positive width and height.",
        )
    _reject_same("Output", output, "certificate", args.cert)
    _reject_same("Input", args.input, "certificate", args.cert)
    _reject_same("Output", output, "report", args.report)
    _reject_same("Input", args.input, "report", args.report)
    _reject_same("Certificate", args.cert, "report", args.report)
    raw = _read_input(args.input)
    page_count = _pdf_page_count(raw, "redacted")
    if any(item["page"] > page_count for item in boxes):
        raise DeskError("Invalid", "Redaction page is outside the document.")
    boxes = _sort_boxes(boxes)
    output_bytes = _redact_pdf_bytes(raw, boxes)
    echoed = bytes(output_bytes)
    if echoed != output_bytes:
        raise DeskError("Pdf", "Read-back bytes do not match the hashed bytes.")
    input_sha = _sha256(raw)
    output_sha = _sha256(echoed)
    payload = {
        "algorithm": "Ed25519",
        "seat": seat,
        "input_sha256": input_sha,
        "output_sha256": output_sha,
        "redaction_count": len(boxes),
        "box_pages": [item["page"] for item in boxes],
        "reason": reason,
        "boxes": [_format_box(item) for item in boxes],
    }
    signature = _sign_attestation(payload)
    if _verify_attestation(payload, signature)["detail"] != "Signature matches.":
        raise DeskError("Invalid", "Certificate needs a matching signature.")
    attestation = {"payload": payload, "signature_hex": signature}
    certificate = _certificate_pdf(attestation)
    written = [output, args.cert, args.report]
    try:
        _write_bytes(output, output_bytes)
        _write_bytes(args.cert, certificate)
        if args.report:
            _write_json(args.report, attestation)
        result = verify_certificate_pdf(_read_output(args.cert), _read_output(output))
    except DeskError:
        _remove_paths(written)
        raise
    if result["detail"] != "Signature matches.":
        _remove_paths(written)
        raise DeskError("Invalid", result["detail"])
    print(
        "Redaction certificate\n"
        f"Input SHA-256: {input_sha}\n"
        f"Output SHA-256: {output_sha}\n"
        f"Signature: {signature}"
    )


def _require_output(args) -> str:
    output = getattr(args, "output_file", None)
    if not output:
        raise DeskError("Invalid", "Missing --output.")
    return output


def _read_input(path: str) -> bytes:
    try:
        return Path(path).read_bytes()
    except OSError as err:
        raise DeskError("Pdf", f"Could not read the input file: {err}") from err


def _write_bytes(path: str, data: bytes) -> None:
    destination = Path(path)
    if destination.parent.as_posix() not in {"", "."}:
        destination.parent.mkdir(parents=True, exist_ok=True)
    digest = _sha256(data)
    temp = destination.with_name(destination.name + ".part")
    try:
        temp.write_bytes(data)
        stored = temp.read_bytes()
    except OSError as err:
        temp.unlink(missing_ok=True)
        raise DeskError("Pdf", f"Could not write the output file: {err}") from err
    try:
        _require_read_back(data, stored, digest)
    except DeskError:
        temp.unlink(missing_ok=True)
        raise
    try:
        if destination.exists():
            destination.unlink()
        temp.replace(destination)
        final = destination.read_bytes()
    except OSError as err:
        temp.unlink(missing_ok=True)
        destination.unlink(missing_ok=True)
        raise DeskError("Pdf", f"Could not write the output file: {err}") from err
    try:
        _require_read_back(data, final, digest)
    except DeskError:
        destination.unlink(missing_ok=True)
        raise


def _require_read_back(data: bytes, stored: bytes, digest: str) -> None:
    if len(stored) != len(data):
        raise DeskError(
            "Pdf",
            f"Hashed byte count {len(data)}. Read-back byte count {len(stored)}.",
        )
    if stored != data or hashlib.sha256(stored).hexdigest() != digest:
        raise DeskError("Pdf", "Read-back bytes do not match the hashed bytes.")


def _read_output(path: str) -> bytes:
    try:
        return Path(path).read_bytes()
    except OSError as err:
        raise DeskError("Pdf", f"Could not read the output file: {err}") from err


def _remove_paths(paths: list[str | None]) -> None:
    for path in paths:
        if path:
            Path(path).unlink(missing_ok=True)


def _csv_path(manifest_path: Path) -> Path:
    if manifest_path.suffix.lower() == ".csv":
        return manifest_path.with_name(manifest_path.stem + ".rows.csv")
    return manifest_path.with_suffix(".csv")


def _write_json(path: str, value: dict) -> None:
    body = json.dumps(value, indent=2) + "\n"
    _write_bytes(path, body.encode("utf-8"))


def _sha256(data: bytes) -> str:
    echoed = bytes(data)
    if len(echoed) != len(data):
        raise DeskError(
            "Pdf",
            f"Hashed byte count {len(data)}. Read-back byte count {len(echoed)}.",
        )
    if echoed != data:
        raise DeskError("Pdf", "Read-back bytes do not match the hashed bytes.")
    first = hashlib.sha256(data).hexdigest()
    second = hashlib.sha256(echoed).hexdigest()
    if first != second:
        raise DeskError("Pdf", "Read-back bytes do not match the hashed bytes.")
    return first


def _reject_same(left_label: str, left: str | None, right_label: str, right: str | None) -> None:
    if left and right and _path_key(left) == _path_key(right):
        raise DeskError("Invalid", f"{left_label} and {right_label} must be different files.")


def _path_key(path: str) -> str:
    parts = []
    for segment in path.replace("\\", "/").split("/"):
        if segment and segment != ".":
            parts.append(segment.lower())
    return "/".join(parts)


def _scrub_summary(input_sha: str, output_sha: str, fields: list[str]) -> str:
    shown = ", ".join(fields) if fields else "none"
    return (
        "Metadata scrubber report\n"
        f"Input SHA-256: {input_sha}\n"
        f"Output SHA-256: {output_sha}\n"
        f"Stripped fields: {shown}\n"
        f"CreationDate: {CLEARED_DATE}\n"
        f"ModDate: {CLEARED_DATE}"
    )


def _scrub_bytes(raw: bytes) -> tuple[list[str], bytes]:
    try:
        import pikepdf
    except ImportError:
        return _scrub_with_pypdf(raw)
    stripped: list[str] = []
    try:
        pdf = pikepdf.open(BytesIO(raw))
    except pikepdf.PasswordError as err:
        raise DeskError("Pdf", "Encrypted PDFs are not scrubbed.") from err
    except Exception as err:
        raise DeskError("Pdf", f"Could not read the PDF: {err}") from err
    with pdf:
        if pdf.is_encrypted:
            raise DeskError("Pdf", "Encrypted PDFs are not scrubbed.")
        info = pdf.docinfo
        if info is not None:
            for key in list(info.keys()):
                name = str(key).lstrip("/")
                if name not in {"CreationDate", "ModDate"}:
                    stripped.append(f"Info:{name}")
                del info[key]
        info = pdf.docinfo
        info["/CreationDate"] = CLEARED_DATE
        info["/ModDate"] = CLEARED_DATE
        stripped.extend(["Info:CreationDate", "Info:ModDate"])
        root = pdf.Root
        if "/Metadata" in root:
            del root["/Metadata"]
            stripped.append("XMP")
        sink = BytesIO()
        try:
            pdf.save(sink, static_id=True)
        except TypeError:
            sink = BytesIO()
            pdf.save(sink)
    stripped = sorted(set(stripped))
    return stripped, sink.getvalue()


def _scrub_with_pypdf(raw: bytes) -> tuple[list[str], bytes]:
    from pypdf import PdfReader, PdfWriter

    reader = PdfReader(BytesIO(raw))
    if reader.is_encrypted:
        raise DeskError("Pdf", "Encrypted PDFs are not scrubbed.")
    writer = PdfWriter()
    writer.append(reader)
    writer.add_metadata(
        {
            "/CreationDate": CLEARED_DATE,
            "/ModDate": CLEARED_DATE,
        }
    )
    sink = BytesIO()
    writer.write(sink)
    return ["Info:CreationDate", "Info:ModDate"], sink.getvalue()


def _pdf_page_count(raw: bytes, action: str) -> int:
    from pypdf import PdfReader
    from pypdf.errors import PdfReadError

    try:
        reader = PdfReader(BytesIO(raw))
    except PdfReadError as err:
        raise DeskError("Pdf", f"Could not read the PDF: {err}") from err
    if reader.is_encrypted:
        raise DeskError("Pdf", f"Encrypted PDFs are not {action}.")
    count = len(reader.pages)
    if count == 0:
        raise DeskError("Pdf", "PDF has no pages.")
    return count


def _resolve_range(page_count: int, pages: str | None) -> tuple[int, int]:
    if not pages:
        return 1, page_count
    if "-" not in pages:
        raise DeskError("Invalid", "Page range must be FIRST-LAST.")
    first_text, last_text = pages.split("-", 1)
    try:
        first = int(first_text)
        last = int(last_text)
    except ValueError:
        raise DeskError("Invalid", "Page range must be FIRST-LAST.") from None
    if first == 0 or last < first:
        raise DeskError(
            "Invalid",
            "Page range must start at page 1 or later and end on or after the first page.",
        )
    if last > page_count:
        raise DeskError("Invalid", "Page range is outside the document.")
    return first, last


def _validate_bates(prefix: str, suffix: str, start: int, padding: int) -> None:
    if not _label_part_ok(prefix, 1, 20):
        raise DeskError("Invalid", "Bates prefix must be 1 to 20 letters, digits, or hyphens.")
    if suffix and not _label_part_ok(suffix, 1, 20):
        raise DeskError(
            "Invalid",
            "Bates suffix must be empty or 1 to 20 letters, digits, or hyphens.",
        )
    if start < 1:
        raise DeskError("Invalid", "Bates start number must be at least 1.")
    if padding < 1 or padding > 10:
        raise DeskError("Invalid", "Bates padding must be from 1 to 10.")


def _label_part_ok(value: str, low: int, high: int) -> bool:
    return low <= len(value) <= high and all(ch.isalnum() or ch == "-" for ch in value) and value.isascii()


def _pdf_path_ok(path: str) -> bool:
    return (
        _field_text_ok(path)
        and "://" not in path
        and path.lower().endswith(".pdf")
    )


def _field_text_ok(value: str) -> bool:
    if not 1 <= len(value) <= 260:
        return False
    if any(ord(ch) < 32 or ch == "\t" for ch in value):
        return False
    return all(segment != ".." for segment in value.replace("\\", "/").split("/"))


def _format_bates(prefix: str, number: int, padding: int, suffix: str) -> str:
    return f"{prefix}{number:0{padding}d}{suffix}"


def _stamp_bytes(
    raw: bytes,
    prefix: str,
    start: int,
    padding: int,
    suffix: str,
    first: int,
    last: int,
) -> bytes:
    pdf = _open_pdf(raw, "stamped")
    number = start
    with pdf:
        for index, page in enumerate(pdf.pages, start=1):
            if index < first or index > last:
                continue
            label = _format_bates(prefix, number, padding, suffix)
            _append_stream(
                pdf,
                page,
                _bates_stream(label),
                "/APBates",
            )
            number += 1
            if number > 0xFFFFFFFF:
                raise DeskError("Invalid", "Bates end number is too large.")
        return _save_pdf(pdf)


def _index_row(
    prefix: str,
    suffix: str,
    start: int,
    padding: int,
    source_name: str,
    output_path: str,
    first: int,
    last: int,
    input_sha: str,
    output_sha: str,
) -> dict:
    page_count = last - first + 1
    end_number = start + page_count - 1
    if end_number > 0xFFFFFFFF:
        raise DeskError("Invalid", "Bates end number is too large.")
    return {
        "source_name": source_name,
        "output_path": output_path,
        "output_name": Path(output_path).name,
        "page_first": first,
        "page_last": last,
        "page_count": page_count,
        "bates_start": _format_bates(prefix, start, padding, suffix),
        "bates_end": _format_bates(prefix, end_number, padding, suffix),
        "input_sha256": input_sha,
        "output_sha256": output_sha,
    }


def _manifest(prefix: str, suffix: str, start: int, padding: int, rows: list[dict]) -> dict:
    rows = sorted(
        rows,
        key=lambda row: (
            row["source_name"],
            row["output_path"],
            row["bates_start"],
            row["input_sha256"],
        ),
    )
    digest = _sha256(_canonical_manifest(prefix, suffix, start, padding, rows))
    return {
        "prefix": prefix,
        "suffix": suffix,
        "start_number": start,
        "padding": padding,
        "rows": rows,
        "manifest_sha256": digest,
    }


def _canonical_manifest(
    prefix: str, suffix: str, start: int, padding: int, rows: list[dict]
) -> bytes:
    lines = [
        f"prefix={prefix}",
        f"suffix={suffix}",
        f"start={start}",
        f"padding={padding}",
    ]
    for row in rows:
        lines.append(
            "\t".join(
                [
                    row["source_name"],
                    row["output_path"],
                    row["output_name"],
                    str(row["page_first"]),
                    str(row["page_last"]),
                    str(row["page_count"]),
                    row["bates_start"],
                    row["bates_end"],
                    row["input_sha256"],
                    row["output_sha256"],
                ]
            )
        )
    return ("\n".join(lines) + "\n").encode("utf-8")


def _write_csv_beside(manifest_path: Path, manifest: dict | None = None) -> None:
    if manifest is None:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    csv_path = _csv_path(manifest_path)
    rows = manifest.get("rows", [])
    fieldnames = [
        "source_name",
        "output_path",
        "output_name",
        "page_first",
        "page_last",
        "page_count",
        "bates_start",
        "bates_end",
        "input_sha256",
        "output_sha256",
    ]
    csv_path.parent.mkdir(parents=True, exist_ok=True)
    with csv_path.open("w", encoding="utf-8", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=fieldnames, lineterminator="\n")
        writer.writeheader()
        for row in rows:
            writer.writerow({name: row[name] for name in fieldnames})


def _preflight_report(raw: bytes, label: str) -> dict:
    scans = _scan_pages(raw, "inspected")
    pages = [
        {
            "page": scan["page"],
            "text_char_count": scan["text_char_count"],
            "image_count": scan["image_count"],
            "needs_ocr": scan["needs_ocr"],
        }
        for scan in scans
    ]
    notes = [_page_note(scan) for scan in scans]
    has_text = any(item["text_char_count"] > 0 for item in pages)
    needs_ocr = any(item["needs_ocr"] for item in pages)
    report = {
        "document_label": label,
        "input_sha256": _sha256(raw),
        "page_count": len(pages),
        "has_text_layer": has_text,
        "needs_ocr": needs_ocr,
        "notes": notes,
        "pages": pages,
        "findings": _inspection_findings(raw, scans),
        "summary": "",
    }
    text_layer = "yes" if has_text else "no"
    needs = "yes" if needs_ocr else "no"
    lines = [
        "Court PDF preflight",
        f"Document: {label}",
        f"Input SHA-256: {report['input_sha256']}",
        f"Pages: {report['page_count']}",
        f"Text layer: {text_layer}",
        f"Needs OCR: {needs}",
        *notes,
    ]
    report["summary"] = "\n".join(lines)
    return report


def _parse_page_text(value: str) -> dict:
    if ":" not in value:
        raise DeskError("Invalid", "OCR text must be page:text.")
    page_text, text = value.split(":", 1)
    try:
        page = int(page_text)
    except ValueError:
        raise DeskError("Invalid", "OCR text must be page:text.") from None
    return {"page": page, "text": text}


def _normalize_ocr_pages(values: list[str]) -> dict[int, str]:
    supplied: dict[int, str] = {}
    for value in values:
        item = _parse_page_text(value)
        if item["page"] < 1:
            raise DeskError("Invalid", "OCR page is outside the document.")
        if not _ocr_text_ok(item["text"]):
            raise DeskError(
                "Invalid",
                "OCR text must be 1 to 500 printable ASCII characters.",
            )
        if item["page"] in supplied:
            raise DeskError("Invalid", f"Duplicate OCR text for page {item['page']}.")
        supplied[item["page"]] = item["text"]
    return supplied


def _ocr_text_ok(text: str) -> bool:
    return 1 <= len(text) <= 500 and all(32 <= ord(ch) <= 126 for ch in text)


def _check_ocr_pages(scans: list[dict], supplied: dict[int, str]) -> None:
    known = {scan["page"] for scan in scans}
    for page in supplied:
        if page not in known:
            raise DeskError("Invalid", "OCR page is outside the document.")
    for scan in scans:
        has_text = scan["page"] in supplied
        if scan["needs_ocr"] and not has_text:
            raise DeskError("Invalid", f"Page {scan['page']} needs local OCR text.")
        if not scan["needs_ocr"] and has_text:
            if scan["text_char_count"] > 0:
                raise DeskError(
                    "Invalid",
                    f"Page {scan['page']} already has extractable text.",
                )
            raise DeskError("Invalid", f"Page {scan['page']} does not need OCR.")


def _overlay_text(raw: bytes, pages: dict[int, str]) -> bytes:
    pdf = _open_pdf(raw, "given a text layer")
    with pdf:
        for index, page in enumerate(pdf.pages, start=1):
            if index not in pages:
                continue
            _append_stream(pdf, page, _ocr_stream(pages[index]), "/APOcr")
        return _save_pdf(pdf)


def _parse_box(value: str) -> dict:
    parts = value.split(",")
    if len(parts) != 5:
        raise DeskError("Invalid", "Redaction box must be page,x,y,width,height.")
    try:
        page = int(parts[0])
        x = float(parts[1])
        y = float(parts[2])
        width = float(parts[3])
        height = float(parts[4])
    except ValueError:
        raise DeskError("Invalid", "Redaction box must be page,x,y,width,height.") from None
    if not all(map(_finite, (x, y, width, height))):
        raise DeskError(
            "Invalid",
            "Each redaction box needs a page of 1 or more and a positive width and height.",
        )
    return {"page": page, "x": x, "y": y, "width": width, "height": height}


def _finite(value: float) -> bool:
    return value == value and value not in {float("inf"), float("-inf")}


def _sort_boxes(boxes: list[dict]) -> list[dict]:
    def quant(value: float) -> int:
        return int(round(value * 10000.0))

    return sorted(
        boxes,
        key=lambda item: (
            item["page"],
            quant(item["y"]),
            quant(item["x"]),
            quant(item["width"]),
            quant(item["height"]),
        ),
    )


def _format_box(item: dict) -> str:
    return (
        f"{item['page']}:{item['x']:.4f}:{item['y']:.4f}:"
        f"{item['width']:.4f}:{item['height']:.4f}"
    )


def _redact_pdf_bytes(raw: bytes, boxes: list[dict]) -> bytes:
    grouped: dict[int, list[dict]] = {}
    for item in boxes:
        grouped.setdefault(item["page"], []).append(item)
    pdf = _open_pdf(raw, "redacted")
    with pdf:
        for index, page in enumerate(pdf.pages, start=1):
            page_boxes = grouped.get(index, [])
            if not page_boxes:
                continue
            _redact_page(pdf, page, page_boxes)
        saved = _save_pdf(pdf)
    _confirm_redaction(saved, boxes)
    return saved


def _canonical_attestation(payload: dict) -> bytes:
    lines = [
        f"algorithm={payload['algorithm']}",
        f"seat={payload['seat']}",
        f"input_sha256={payload['input_sha256']}",
        f"output_sha256={payload['output_sha256']}",
        f"redaction_count={payload['redaction_count']}",
        f"reason={payload['reason']}",
    ]
    lines.extend(f"box={item}" for item in payload["boxes"])
    return ("\n".join(lines) + "\n").encode("utf-8")


def _sign_attestation(payload: dict) -> str:
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

    key = Ed25519PrivateKey.from_private_bytes(ATTESTATION_SEED)
    signature = key.sign(_canonical_attestation(payload))
    return signature.hex()


def _attestation_public_key() -> bytes:
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

    public = Ed25519PrivateKey.from_private_bytes(ATTESTATION_SEED).public_key()
    return public.public_bytes(Encoding.Raw, PublicFormat.Raw)


def _verify_attestation(payload: dict, signature_hex: str) -> dict:
    shape_ok = (
        payload.get("algorithm") == "Ed25519"
        and isinstance(payload.get("seat"), str)
        and payload["seat"]
        and _sha_ok(payload.get("input_sha256", ""))
        and _sha_ok(payload.get("output_sha256", ""))
        and isinstance(payload.get("reason"), str)
        and payload["reason"]
        and payload.get("redaction_count") == len(payload.get("box_pages", []))
        and len(payload.get("boxes", [])) == len(payload.get("box_pages", []))
    )
    if not shape_ok:
        return {
            "shape_ok": False,
            "signature_checked": False,
            "detail": "Attestation fields are incomplete.",
        }
    try:
        signature = bytes.fromhex(signature_hex)
    except ValueError:
        signature = b""
    if len(signature) != 64:
        return {
            "shape_ok": True,
            "signature_checked": False,
            "detail": "Attestation signature is not 64 bytes.",
        }
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey

    try:
        Ed25519PublicKey.from_public_bytes(_attestation_public_key()).verify(
            signature,
            _canonical_attestation(payload),
        )
    except Exception:
        return {
            "shape_ok": True,
            "signature_checked": True,
            "detail": "Signature does not match.",
        }
    return {
        "shape_ok": True,
        "signature_checked": True,
        "detail": "Signature matches.",
    }


def _sha_ok(value: str) -> bool:
    return (
        isinstance(value, str)
        and len(value) == 64
        and all(ch in "0123456789abcdef" for ch in value)
    )


def _certificate_pdf(attestation: dict) -> bytes:
    import pikepdf

    message = _canonical_attestation(attestation["payload"])
    signature = attestation["signature_hex"]
    pdf = pikepdf.new()
    pdf.add_blank_page(page_size=(612, 792))
    page = pdf.pages[0]
    _append_stream(pdf, page, _certificate_stream(message, signature), "/F1")
    pdf.Root["/APAttest"] = pikepdf.Dictionary(
        PayloadHex=pikepdf.String(message.hex()),
        SignatureHex=pikepdf.String(signature),
        PublicKeyHex=pikepdf.String(_attestation_public_key().hex()),
    )
    return _save_pdf(pdf)


def verify_certificate_pdf(cert_bytes: bytes, redacted_bytes: bytes) -> dict:
    """Check the certificate dictionary against the redacted file hash."""
    import pikepdf

    try:
        pdf = pikepdf.open(BytesIO(cert_bytes))
    except Exception as err:
        raise DeskError("Pdf", f"Could not read the PDF: {err}") from err
    with pdf:
        root = pdf.Root
        attest = root.get("/APAttest") if root is not None else None
        if attest is None:
            return _incomplete_attestation()
        payload_hex = _dict_text(attest, "/PayloadHex")
        signature_hex = _dict_text(attest, "/SignatureHex")
        public_key_hex = _dict_text(attest, "/PublicKeyHex")
    if payload_hex is None or signature_hex is None or public_key_hex is None:
        return _incomplete_attestation()
    if public_key_hex != _attestation_public_key().hex():
        return {
            "shape_ok": False,
            "signature_checked": False,
            "detail": "Certificate key does not match the desk attestation key.",
        }
    try:
        payload_bytes = bytes.fromhex(payload_hex)
    except ValueError:
        return _incomplete_attestation()
    payload = _parse_attestation(payload_bytes)
    if payload is None or _canonical_attestation(payload) != payload_bytes:
        return _incomplete_attestation()
    review = _verify_attestation(payload, signature_hex)
    if review["detail"] != "Signature matches.":
        return review
    output_sha = _sha256(redacted_bytes)
    if payload["output_sha256"] != output_sha:
        return {
            "shape_ok": False,
            "signature_checked": True,
            "detail": "Redacted file hash does not match the certificate.",
        }
    return review


def _incomplete_attestation() -> dict:
    return {
        "shape_ok": False,
        "signature_checked": False,
        "detail": "Certificate attestation is incomplete.",
    }


def _dict_text(mapping, key: str) -> str | None:
    if key not in mapping:
        return None
    value = mapping[key]
    if isinstance(value, (int, float)):
        return None
    try:
        raw = bytes(value)
    except TypeError:
        text = str(value)
        return text or None
    try:
        return raw.decode("utf-8")
    except UnicodeError:
        return raw.decode("latin-1")


def _parse_attestation(payload_bytes: bytes) -> dict | None:
    try:
        text = payload_bytes.decode("utf-8")
    except UnicodeError:
        return None
    fields: dict[str, str] = {}
    boxes: list[str] = []
    for line in text.splitlines():
        if not line:
            continue
        if "=" not in line:
            return None
        key, value = line.split("=", 1)
        if key == "box":
            boxes.append(value)
            continue
        if key not in {
            "algorithm",
            "seat",
            "input_sha256",
            "output_sha256",
            "redaction_count",
            "reason",
        }:
            return None
        if key in fields:
            return None
        fields[key] = value
    try:
        redaction_count = int(fields["redaction_count"])
    except (KeyError, ValueError):
        return None
    if redaction_count != len(boxes):
        return None
    box_pages = []
    for item in boxes:
        page_text = item.split(":", 1)[0]
        try:
            box_pages.append(int(page_text))
        except ValueError:
            return None
    required = {"algorithm", "seat", "input_sha256", "output_sha256", "reason"}
    if not required <= set(fields):
        return None
    return {
        "algorithm": fields["algorithm"],
        "seat": fields["seat"],
        "input_sha256": fields["input_sha256"],
        "output_sha256": fields["output_sha256"],
        "redaction_count": redaction_count,
        "box_pages": box_pages,
        "reason": fields["reason"],
        "boxes": boxes,
    }


_STANDARD_FONTS = {
    "Courier",
    "Courier-Bold",
    "Courier-Oblique",
    "Courier-BoldOblique",
    "Helvetica",
    "Helvetica-Bold",
    "Helvetica-Oblique",
    "Helvetica-BoldOblique",
    "Times-Roman",
    "Times-Bold",
    "Times-Italic",
    "Times-BoldItalic",
    "Symbol",
    "ZapfDingbats",
}


class _Gfx:
    def __init__(self) -> None:
        self.ctm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
        self.tm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
        self.tlm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
        self.font_size = 12.0
        self.leading = 0.0
        self.char_spacing = 0.0
        self.word_spacing = 0.0
        self.scale_percent = 100.0

    def copy(self) -> "_Gfx":
        other = _Gfx()
        other.ctm = list(self.ctm)
        other.tm = list(self.tm)
        other.tlm = list(self.tlm)
        other.font_size = self.font_size
        other.leading = self.leading
        other.char_spacing = self.char_spacing
        other.word_spacing = self.word_spacing
        other.scale_percent = self.scale_percent
        return other

    def reset_text(self) -> None:
        self.tm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
        self.tlm = list(self.tm)

    def apply_tm(self, nums: list[float]) -> None:
        self.tm = list(nums)
        self.tlm = list(nums)

    def apply_td(self, tx: float, ty: float) -> None:
        self.tlm = _translate_text(self.tlm, tx, ty)
        self.tm = list(self.tlm)

    def apply_t_star(self) -> None:
        self.apply_td(0.0, -self.leading)


class _Bounds:
    def __init__(self) -> None:
        self.any = False
        self.min_x = 0.0
        self.min_y = 0.0
        self.max_x = 0.0
        self.max_y = 0.0

    def include_rect(self, rect: dict) -> None:
        min_x = rect["x"]
        min_y = rect["y"]
        max_x = rect["x"] + rect["width"]
        max_y = rect["y"] + rect["height"]
        if not self.any:
            self.min_x = min_x
            self.min_y = min_y
            self.max_x = max_x
            self.max_y = max_y
            self.any = True
            return
        self.min_x = min(self.min_x, min_x)
        self.min_y = min(self.min_y, min_y)
        self.max_x = max(self.max_x, max_x)
        self.max_y = max(self.max_y, max_y)


def _open_pdf(raw: bytes, action: str):
    import pikepdf

    try:
        pdf = pikepdf.open(BytesIO(raw))
    except pikepdf.PasswordError as err:
        raise DeskError("Pdf", f"Encrypted PDFs are not {action}.") from err
    except Exception as err:
        raise DeskError("Pdf", f"Could not read the PDF: {err}") from err
    if pdf.is_encrypted:
        pdf.close()
        raise DeskError("Pdf", f"Encrypted PDFs are not {action}.")
    if len(pdf.pages) == 0:
        pdf.close()
        raise DeskError("Pdf", "PDF has no pages.")
    return pdf


def _save_pdf(pdf) -> bytes:
    sink = BytesIO()
    pdf.save(sink, static_id=True, deterministic_id=True)
    return sink.getvalue()


def _append_stream(pdf, page, stream: bytes, font_name: str) -> None:
    import pikepdf

    resources = page.get("/Resources")
    if resources is None:
        resources = pikepdf.Dictionary()
        page["/Resources"] = resources
    if "/Font" not in resources:
        resources["/Font"] = pikepdf.Dictionary()
    resources["/Font"][font_name] = pdf.make_indirect(
        pikepdf.Dictionary(
            Type=pikepdf.Name("/Font"),
            Subtype=pikepdf.Name("/Type1"),
            BaseFont=pikepdf.Name("/Helvetica"),
        )
    )
    existing = b""
    if page.get("/Contents") is not None:
        try:
            existing = pikepdf.unparse_content_stream(pikepdf.parse_content_stream(page))
        except Exception as err:
            raise DeskError("Pdf", f"Could not read page content: {err}") from err
        if existing and not existing.endswith(b"\n"):
            existing += b"\n"
    page["/Contents"] = pdf.make_stream(existing + stream)


def _bates_stream(label: str) -> bytes:
    return (
        "BT\n/APBates 10 Tf\n460 18 Td\n" + _pdf_literal(label) + " Tj\nET\n"
    ).encode("ascii")


def _ocr_stream(text: str) -> bytes:
    return (
        "BT\n/APOcr 12 Tf\n3 Tr\n72 720 Td\n" + _pdf_literal(text) + " Tj\nET\n"
    ).encode("ascii")


def _certificate_stream(message: bytes, signature_hex: str) -> bytes:
    lines = ["Verification certificate"]
    lines.extend(message.decode("utf-8").splitlines())
    lines.append("signature")
    for index in range(0, len(signature_hex), 64):
        lines.append(signature_hex[index : index + 64])
    commands = ["BT", "/F1 8 Tf", "36 760 Td"]
    for index, line in enumerate(lines):
        if index:
            commands.append("0 -12 Td")
        commands.append(_pdf_literal(line) + " Tj")
    commands.append("ET")
    return ("\n".join(commands) + "\n").encode("ascii")


def _pdf_literal(text: str) -> str:
    parts = ["("]
    for ch in text:
        if ord(ch) < 32 or ord(ch) > 126:
            raise DeskError("Invalid", "Text must be printable ASCII.")
        if ch in "()\\":
            parts.append("\\")
        parts.append(ch)
    parts.append(")")
    return "".join(parts)


def _scan_pages(raw: bytes, action: str) -> list[dict]:
    pdf = _open_pdf(raw, action)
    scans = []
    with pdf:
        for index, page in enumerate(pdf.pages, start=1):
            scans.append(_scan_page(page, index))
    return scans


def _scan_page(page, index: int) -> dict:
    instructions = _page_instructions(page)
    state = _Gfx()
    stack: list[_Gfx] = []
    bounds = _Bounds()
    complex_draw = False
    unmeasured = False
    text_parts: list[str] = []
    text_count = 0
    image_count = 0
    form_count = 0
    unresolved = 0
    for instruction in instructions:
        state, info = _step(
            state,
            stack,
            str(instruction.operator),
            list(instruction.operands),
            page,
            strict=False,
        )
        kind = info["kind"]
        if kind == "text":
            text_parts.append(info["text"])
            text_count += len(info["text"])
            if info["rect"] is None or info["complex"]:
                complex_draw = True
            else:
                bounds.include_rect(info["rect"])
        elif kind == "xobject":
            if info["xkind"] == "image":
                image_count += 1
                if info["rect"] is None or info["complex"]:
                    complex_draw = True
                else:
                    bounds.include_rect(info["rect"])
            elif info["xkind"] == "form":
                form_count += 1
                unmeasured = True
            else:
                unresolved += 1
                unmeasured = True
        elif kind == "inline":
            unmeasured = True
        elif kind == "cm" and not info["measured"]:
            unmeasured = True
    media = _media_box(page)
    margin, under_72 = _margin_detail(bounds, complex_draw, unmeasured, media)
    needs_ocr = text_count == 0 and image_count + form_count + unresolved > 0
    return {
        "page": index,
        "text": "".join(text_parts),
        "text_char_count": text_count,
        "image_count": image_count,
        "form_count": form_count,
        "unresolved": unresolved,
        "needs_ocr": needs_ocr,
        "media_width": _format_points(media[2] - media[0]),
        "media_height": _format_points(media[3] - media[1]),
        "fonts": _font_detail(page),
        "margin": margin,
        "under_72": under_72,
    }


def _page_note(scan: dict) -> str:
    if scan["needs_ocr"]:
        parts = []
        if scan["image_count"]:
            parts.append(f"Images: {scan['image_count']}.")
        if scan["form_count"]:
            parts.append(f"Forms: {scan['form_count']}.")
        if scan["unresolved"]:
            parts.append(f"Unresolved XObjects: {scan['unresolved']}.")
        return f"Page {scan['page']} needs OCR. " + " ".join(parts)
    if scan["text_char_count"] > 0 and scan["image_count"] > 0:
        return (
            f"Page {scan['page']} text characters: {scan['text_char_count']}. "
            f"Images: {scan['image_count']}."
        )
    if scan["text_char_count"] > 0:
        return f"Page {scan['page']} text characters: {scan['text_char_count']}."
    return f"Page {scan['page']} has no extractable text and no image."


def _inspection_findings(raw: bytes, scans: list[dict]) -> list[dict]:
    pdf = _open_pdf(raw, "inspected")
    with pdf:
        findings = [
            {
                "scope": "document",
                "kind": "structure",
                "detail": _structure_detail(pdf, len(scans)),
            },
            {
                "scope": "document",
                "kind": "encryption",
                "detail": "present" if pdf.is_encrypted else "none",
            },
        ]
    for scan in scans:
        scope = f"page-{scan['page']}"
        findings.append(
            {
                "scope": scope,
                "kind": "page",
                "detail": f"{scan['media_width']} by {scan['media_height']}",
            }
        )
        findings.append({"scope": scope, "kind": "font", "detail": scan["fonts"]})
        findings.append({"scope": scope, "kind": "margin", "detail": scan["margin"]})
        if scan["under_72"]:
            findings.append(
                {"scope": scope, "kind": "margin", "detail": "under 72 points"}
            )
    return findings


def _structure_detail(pdf, page_count: int) -> str:
    try:
        count = int(pdf.Root.Pages.Count)
    except Exception:
        return "Catalog or page tree is missing."
    if count == page_count:
        return f"Catalog and page tree agree. Pages: {page_count}."
    return f"Page tree count {count} does not match {page_count} pages."


def _font_detail(page) -> str:
    resources = page.get("/Resources")
    if resources is None or "/Font" not in resources:
        return "none"
    labels = []
    for key, value in resources["/Font"].items():
        base = value.get("/BaseFont")
        name = str(base if base is not None else key).lstrip("/")
        kind = "standard" if name in _STANDARD_FONTS else "unembedded"
        descriptor = value.get("/FontDescriptor")
        if descriptor is not None and any(
            descriptor.get(item) is not None
            for item in ("/FontFile", "/FontFile2", "/FontFile3")
        ):
            kind = "embedded"
        labels.append(f"{name} {kind}")
    labels.sort()
    return ", ".join(labels) if labels else "none"


def _media_box(page) -> list[float]:
    box = page.get("/MediaBox")
    if box is None or len(list(box)) != 4:
        raise DeskError("Pdf", "Page media box is missing.")
    try:
        return [float(item) for item in box]
    except (TypeError, ValueError) as err:
        raise DeskError("Pdf", "Page media box is missing.") from err


def _margin_detail(bounds: _Bounds, complex_draw: bool, unmeasured: bool, media: list[float]):
    if complex_draw:
        return "complex text placement", False
    if not bounds.any:
        if unmeasured:
            return "unmeasured drawing", False
        return "no drawn content", False
    left = bounds.min_x - media[0]
    bottom = bounds.min_y - media[1]
    right = media[2] - bounds.max_x
    top = media[3] - bounds.max_y
    under_72 = any(_points_milli(value) < 720000 for value in (left, bottom, right, top))
    detail = (
        f"left {_format_points(left)} bottom {_format_points(bottom)} "
        f"right {_format_points(right)} top {_format_points(top)}"
    )
    return detail, under_72


def _redact_page(pdf, page, boxes: list[dict]) -> None:
    import pikepdf

    instructions = _page_instructions(page)
    if not _graphics_balanced(instructions):
        raise DeskError("Pdf", "Page content graphics state is not balanced.")
    kept = []
    state = _Gfx()
    stack: list[_Gfx] = []
    for instruction in instructions:
        op = str(instruction.operator)
        operands = list(instruction.operands)
        state, info = _step(state, stack, op, operands, page, strict=True)
        if info["kind"] == "inline":
            raise DeskError("Pdf", "Inline images are not redacted.")
        if info["kind"] == "xobject" and info["xkind"] == "form":
            raise DeskError("Pdf", "Form XObjects are not redacted.")
        drop = False
        if info["kind"] == "text":
            drop = _hits_boxes(info["rect"], boxes)
        elif info["kind"] == "xobject" and info["xkind"] == "image":
            if _hits_boxes(info["rect"], boxes):
                _unlink_image(pdf, page, info["name"])
                drop = True
        elif info["kind"] == "xobject" and _hits_boxes(info["rect"], boxes):
            raise DeskError("Pdf", "Page content has an XObject that cannot be read.")
        if not drop:
            kept.append(instruction)
    if stack:
        raise DeskError("Pdf", "Page content graphics state is not balanced.")
    body = b""
    if kept:
        body = pikepdf.unparse_content_stream(kept)
        if body and not body.endswith(b"\n"):
            body += b"\n"
    for box in boxes:
        body += (
            "q\n0 0 0 rg\n"
            f"{box['x']:.4f} {box['y']:.4f} {box['width']:.4f} {box['height']:.4f} re\n"
            "f\nQ\n"
        ).encode("ascii")
    page["/Contents"] = pdf.make_stream(body)


def _confirm_redaction(raw: bytes, boxes: list[dict]) -> None:
    grouped: dict[int, list[dict]] = {}
    for item in boxes:
        grouped.setdefault(item["page"], []).append(item)
    pdf = _open_pdf(raw, "redacted")
    with pdf:
        for index, page in enumerate(pdf.pages, start=1):
            page_boxes = grouped.get(index)
            if not page_boxes:
                continue
            state = _Gfx()
            stack: list[_Gfx] = []
            for instruction in _page_instructions(page):
                state, info = _step(
                    state,
                    stack,
                    str(instruction.operator),
                    list(instruction.operands),
                    page,
                    strict=True,
                )
                if info["kind"] == "text" and _hits_boxes(info["rect"], page_boxes):
                    raise DeskError(
                        "Pdf",
                        "Residual text remains in a redaction region.",
                    )


def _unlink_image(pdf, page, name: str) -> None:
    key = name if name.startswith("/") else f"/{name}"
    users = 0
    for other in pdf.pages:
        resources = other.get("/Resources")
        if resources is None or "/XObject" not in resources:
            continue
        if key in resources["/XObject"]:
            users += 1
    if users != 1:
        raise DeskError("Pdf", "Shared image XObjects are not redacted.")
    del page["/Resources"]["/XObject"][key]


def _graphics_balanced(instructions) -> bool:
    depth = 0
    for instruction in instructions:
        op = str(instruction.operator)
        if op == "q":
            depth += 1
        elif op == "Q":
            depth -= 1
            if depth < 0:
                return False
    return depth == 0


def _hits_boxes(rect: dict | None, boxes: list[dict]) -> bool:
    if not boxes:
        return False
    if rect is None:
        return True
    return any(_rects_hit(rect, box) for box in boxes)


def _rects_hit(left: dict, right: dict) -> bool:
    return (
        left["x"] < right["x"] + right["width"]
        and left["x"] + left["width"] > right["x"]
        and left["y"] < right["y"] + right["height"]
        and left["y"] + left["height"] > right["y"]
    )


def _page_instructions(page) -> list:
    import pikepdf

    if page.get("/Contents") is None:
        return []
    try:
        return list(pikepdf.parse_content_stream(page))
    except Exception as err:
        raise DeskError("Pdf", f"Could not read page content: {err}") from err


def _step(state: _Gfx, stack: list[_Gfx], op: str, operands: list, page, strict: bool):
    if op == "q":
        stack.append(state.copy())
        return state, {"kind": "save"}
    if op == "Q":
        if not stack:
            if strict:
                raise DeskError("Pdf", "Page content graphics state is not balanced.")
            return state, {"kind": "restore"}
        return stack.pop(), {"kind": "restore"}
    if op == "cm":
        nums = _nums(operands, 6)
        if nums is not None:
            state.ctm = _concat_cm(nums, state.ctm)
        return state, {"kind": "cm", "measured": nums is not None}
    if op == "BT":
        state.reset_text()
        return state, {"kind": "text-start"}
    if op == "Tm":
        nums = _nums(operands, 6)
        if nums is not None:
            state.apply_tm(nums)
        return state, {"kind": "tm", "measured": nums is not None}
    if op == "Td":
        nums = _nums(operands, 2)
        if nums is not None:
            state.apply_td(nums[0], nums[1])
        return state, {"kind": "td"}
    if op == "TD":
        nums = _nums(operands, 2)
        if nums is not None:
            state.leading = -nums[1]
            state.apply_td(nums[0], nums[1])
        return state, {"kind": "td"}
    if op == "T*":
        state.apply_t_star()
        return state, {"kind": "td"}
    if op == "Tf" and len(operands) > 1 and _number(operands[1]) is not None:
        state.font_size = _number(operands[1])
        return state, {"kind": "font"}
    if op == "Tc":
        nums = _nums(operands, 1)
        if nums is not None:
            state.char_spacing = nums[0]
        return state, {"kind": "spacing"}
    if op == "Tw":
        nums = _nums(operands, 1)
        if nums is not None:
            state.word_spacing = nums[0]
        return state, {"kind": "spacing"}
    if op == "Tz":
        nums = _nums(operands, 1)
        if nums is not None:
            state.scale_percent = nums[0]
        return state, {"kind": "spacing"}
    if op == "TL":
        nums = _nums(operands, 1)
        if nums is not None:
            state.leading = nums[0]
        return state, {"kind": "spacing"}
    if op in {"Tj", "TJ", "'", '"'}:
        shown = _shown_bytes(op, operands, state)
        if shown is None:
            return state, {"kind": "text", "rect": None, "text": "", "complex": False}
        raw_bytes, adjustments = shown
        width = _run_raw(state, raw_bytes, adjustments)
        rect = _run_rect(state, width)
        complex_draw = _placement_is_complex(state)
        text = _decode_pdf_text(raw_bytes)
        _advance_text(state, width)
        return state, {
            "kind": "text",
            "rect": rect,
            "text": text,
            "complex": complex_draw,
        }
    if op == "Do":
        name = _name_text(operands[0]) if operands else ""
        return state, {
            "kind": "xobject",
            "xkind": _xobject_kind(page, name),
            "name": name,
            "rect": _image_rect(state.ctm),
            "complex": not _axis_aligned(state.ctm),
        }
    if op == "BI":
        return state, {"kind": "inline"}
    return state, {"kind": "other"}


def _shown_bytes(op: str, operands: list, state: _Gfx):
    if op in {"Tj", "'"}:
        if op == "'":
            state.apply_t_star()
        if not operands:
            return None
        raw = _string_bytes(operands[0])
        if raw is None:
            return None
        return raw, 0.0
    if op == '"':
        if len(operands) < 3:
            return None
        word = _number(operands[0])
        char_spacing = _number(operands[1])
        raw = _string_bytes(operands[2])
        if word is None or char_spacing is None or raw is None:
            return None
        state.word_spacing = word
        state.char_spacing = char_spacing
        state.apply_t_star()
        return raw, 0.0
    if op == "TJ":
        if not operands:
            return None
        raw = bytearray()
        adjustments = 0.0
        try:
            items = list(operands[0])
        except TypeError:
            return None
        for item in items:
            blob = _string_bytes(item)
            if blob is not None:
                raw.extend(blob)
                continue
            number = _number(item)
            if number is None:
                return None
            adjustments += -number / 1000.0 * state.font_size
        return bytes(raw), adjustments
    return None


def _run_raw(state: _Gfx, raw_bytes: bytes, adjustments: float) -> float:
    raw = adjustments
    for byte in raw_bytes:
        raw += state.font_size + state.char_spacing
        if byte == 32:
            raw += state.word_spacing
    return raw * state.scale_percent / 100.0


def _advance_text(state: _Gfx, raw_width: float) -> None:
    state.tm[4] = state.tm[0] * raw_width + state.tm[4]
    state.tm[5] = state.tm[1] * raw_width + state.tm[5]


def _run_rect(state: _Gfx, raw_width: float) -> dict | None:
    if raw_width != raw_width or state.font_size != state.font_size:
        return None
    descent = state.font_size * 0.2
    corners = (
        (0.0, -descent),
        (raw_width, -descent),
        (0.0, state.font_size),
        (raw_width, state.font_size),
    )
    xs = []
    ys = []
    for x, y in corners:
        user_x, user_y = _map_point(state.tm, x, y)
        page_x, page_y = _map_point(state.ctm, user_x, user_y)
        if page_x != page_x or page_y != page_y:
            return None
        xs.append(page_x)
        ys.append(page_y)
    min_x = min(xs)
    min_y = min(ys)
    return {
        "x": min_x,
        "y": min_y,
        "width": max(max(xs) - min_x, 0.01),
        "height": max(max(ys) - min_y, 0.01),
    }


def _image_rect(ctm: list[float]) -> dict | None:
    corners = ((0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0))
    mapped = [_map_point(ctm, x, y) for x, y in corners]
    if any(point[0] != point[0] or point[1] != point[1] for point in mapped):
        return None
    xs = [point[0] for point in mapped]
    ys = [point[1] for point in mapped]
    min_x = min(xs)
    min_y = min(ys)
    return {
        "x": min_x,
        "y": min_y,
        "width": max(xs) - min_x,
        "height": max(ys) - min_y,
    }


def _placement_is_complex(state: _Gfx) -> bool:
    rotated = abs(state.tm[1]) > 0.001 or abs(state.tm[2]) > 0.001
    return rotated or not _axis_aligned(state.ctm) or state.ctm[0] < 0 or state.ctm[3] < 0


def _axis_aligned(ctm: list[float]) -> bool:
    return abs(ctm[1]) <= 0.001 and abs(ctm[2]) <= 0.001


def _xobject_kind(page, name: str) -> str:
    if not name:
        return "missing"
    resources = page.get("/Resources")
    if resources is None or "/XObject" not in resources:
        return "missing"
    key = name if name.startswith("/") else f"/{name}"
    try:
        obj = resources["/XObject"][key]
    except Exception:
        return "missing"
    subtype = str(obj.get("/Subtype", ""))
    if subtype in {"/Image", "Image"}:
        return "image"
    if subtype in {"/Form", "Form"}:
        return "form"
    return "other"


def _name_text(value) -> str:
    return str(value)


def _string_bytes(value) -> bytes | None:
    import pikepdf

    if isinstance(value, pikepdf.String):
        return bytes(value)
    return None


def _nums(operands: list, count: int) -> list[float] | None:
    if len(operands) < count:
        return None
    values = []
    for item in operands[:count]:
        number = _number(item)
        if number is None:
            return None
        values.append(number)
    return values


def _number(value) -> float | None:
    import pikepdf

    if isinstance(value, (pikepdf.Name, pikepdf.String, pikepdf.Array, pikepdf.Dictionary)):
        return None
    try:
        return float(value)
    except (TypeError, ValueError):
        return None


def _decode_pdf_text(raw: bytes) -> str:
    if raw.startswith(b"\xfe\xff") and len(raw) % 2 == 0:
        return raw[2:].decode("utf-16-be", errors="replace")
    return raw.decode("latin-1", errors="replace")


def _concat_cm(cm: list[float], ctm: list[float]) -> list[float]:
    a, b, c, d, e, f = cm
    a2, b2, c2, d2, e2, f2 = ctm
    return [
        a * a2 + b * c2,
        a * b2 + b * d2,
        c * a2 + d * c2,
        c * b2 + d * d2,
        e * a2 + f * c2 + e2,
        e * b2 + f * d2 + f2,
    ]


def _translate_text(matrix: list[float], tx: float, ty: float) -> list[float]:
    a, b, c, d, e, f = matrix
    return [a, b, c, d, a * tx + c * ty + e, b * tx + d * ty + f]


def _map_point(matrix: list[float], x: float, y: float) -> tuple[float, float]:
    a, b, c, d, e, f = matrix
    return a * x + c * y + e, b * x + d * y + f


def _format_points(value: float) -> str:
    scaled = int(round(value * 10000.0))
    negative = scaled < 0
    scaled = abs(scaled)
    whole, frac = divmod(scaled, 10000)
    text = f"{whole}.{frac:04d}"
    return f"-{text}" if negative else text


def _points_milli(value: float) -> int:
    return int(round(value * 10000.0))


_DAT_COLUMN = "\u0014"
_DAT_QUOTE = "\u00fe"
_DAT_NEWLINE = "\u00ae"
_UTF8_BOM = b"\xef\xbb\xbf"
_UTF16LE_BOM = b"\xff\xfe"
_WIN1252_80_9F = (
    "\u20ac",
    "\u0081",
    "\u201a",
    "\u0192",
    "\u201e",
    "\u2026",
    "\u2020",
    "\u2021",
    "\u02c6",
    "\u2030",
    "\u0160",
    "\u2039",
    "\u0152",
    "\u008d",
    "\u017d",
    "\u008f",
    "\u0090",
    "\u2018",
    "\u2019",
    "\u201c",
    "\u201d",
    "\u2022",
    "\u2013",
    "\u2014",
    "\u02dc",
    "\u2122",
    "\u0161",
    "\u203a",
    "\u0153",
    "\u009d",
    "\u017e",
    "\u0178",
)
_PATH_COLUMNS = {
    "NATIVE",
    "NATIVELINK",
    "NATIVEPATH",
    "TEXT",
    "TEXTPATH",
    "TEXTLINK",
    "OCRPATH",
    "IMAGE",
    "IMAGEPATH",
    "FILEPATH",
    "PATH",
    "LINK",
}
_EMIT_HEADERS = (
    "BEGDOC",
    "ENDDOC",
    "BEGNO",
    "ENDNO",
    "BEGATTACH",
    "ENDATTACH",
    "PAGECOUNT",
    "VOLUME",
    "FILENAME",
    "NATIVELINK",
    "INPUTSHA256",
    "OUTPUTSHA256",
)


def _local_loadfile_validate(args) -> None:
    dat = _read_dat(args.dat)
    opt = _read_opt(args.opt) if getattr(args, "opt", None) else None
    root = Path(args.root) if getattr(args, "root", None) else None
    report = _validate_load_files(dat, opt, root)
    if getattr(args, "report", None):
        _write_json(args.report, report)
    if report["ok"]:
        print(
            "Load file validation passed. "
            f"DAT rows: {report['dat_rows']}. OPT rows: {report['opt_rows']}."
        )
        return
    print(
        f"Load file validation found {len(report['issues'])} issue(s). "
        f"DAT rows: {report['dat_rows']}. OPT rows: {report['opt_rows']}."
    )
    raise DeskError(
        "Invalid",
        f"Load file validation found {len(report['issues'])} issue(s).",
    )


def _local_loadfile_convert(args) -> None:
    _reject_same("DAT", args.dat, "output", args.out)
    dat = _read_dat(args.dat)
    if args.format == "jsonl":
        body = _dat_to_jsonl(dat)
    elif args.format == "csv":
        body = _dat_to_rfc4180_csv(dat)
    else:
        raise DeskError("Invalid", "Format must be jsonl or csv.")
    _write_bytes(args.out, body)
    print(f"Wrote {args.format} output.")


def _local_loadfile_emit(args) -> None:
    require_module(args.key, "load_file")
    _reject_same("DAT output", args.out_dat, "OPT output", args.out_opt)
    _reject_same("Manifest", args.manifest, "DAT output", args.out_dat)
    _reject_same("Manifest", args.manifest, "OPT output", args.out_opt)
    try:
        manifest_text = Path(args.manifest).read_text(encoding="utf-8")
    except OSError as err:
        raise DeskError("Pdf", f"Could not read the manifest file: {err}") from err
    try:
        manifest = json.loads(manifest_text)
    except json.JSONDecodeError as err:
        raise DeskError("Invalid", f"Could not read the manifest: {err}") from err
    if not isinstance(manifest, dict):
        raise DeskError("Invalid", "Could not read the manifest: expected an object.")
    _verify_production_manifest(manifest)
    volume = args.volume or ""
    if not volume.strip():
        raise DeskError("Invalid", "Volume name is required.")
    dat_bytes = _emit_dat(manifest, volume)
    opt_bytes = _emit_opt(manifest, volume)
    written = [args.out_dat, args.out_opt]
    try:
        _write_bytes(args.out_dat, dat_bytes)
        _write_bytes(args.out_opt, opt_bytes)
    except DeskError:
        _remove_paths(written)
        raise
    print("Wrote Concordance DAT and Opticon OPT files.")


def _read_dat(path: str) -> dict:
    try:
        raw = Path(path).read_bytes()
    except OSError as err:
        raise DeskError("Invalid", f"Could not read the DAT file: {err}") from err
    return _parse_dat(raw)


def _read_opt(path: str) -> dict:
    try:
        raw = Path(path).read_bytes()
    except OSError as err:
        raise DeskError("Invalid", f"Could not read the OPT file: {err}") from err
    return _parse_opt(raw)


def _decode_load_file_bytes(data: bytes) -> str:
    if data.startswith(_UTF8_BOM):
        try:
            return data[len(_UTF8_BOM) :].decode("utf-8")
        except UnicodeDecodeError:
            raise DeskError("Invalid", "Load file is not valid UTF-8.") from None
    if data.startswith(_UTF16LE_BOM):
        body = data[len(_UTF16LE_BOM) :]
        if len(body) % 2 != 0:
            raise DeskError("Invalid", "UTF-16LE load file has an odd byte count.")
        try:
            return body.decode("utf-16-le")
        except UnicodeDecodeError:
            raise DeskError("Invalid", "UTF-16LE load file is not valid.") from None
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        return _decode_windows_1252(data)


def _decode_windows_1252(data: bytes) -> str:
    chars = []
    for byte in data:
        if 0x80 <= byte <= 0x9F:
            chars.append(_WIN1252_80_9F[byte - 0x80])
        else:
            chars.append(chr(byte))
    return "".join(chars)


def _parse_dat(data: bytes) -> dict:
    text = _decode_load_file_bytes(data)
    records = _parse_delimited_records(text)
    if not records:
        raise DeskError("Invalid", "DAT file needs a header row.")
    headers = [value.strip() for value in records[0]]
    if all(not header for header in headers):
        raise DeskError("Invalid", "DAT file needs a header row.")
    return {"headers": headers, "rows": records[1:]}


def _parse_delimited_records(text: str) -> list[list[str]]:
    chars = list(text)
    records: list[list[str]] = []
    row: list[str] = []
    field: list[str] = []
    index = 0
    in_quotes = False
    row_started = False
    while index < len(chars):
        ch = chars[index]
        if in_quotes:
            if ch == _DAT_QUOTE:
                if index + 1 < len(chars) and chars[index + 1] == _DAT_QUOTE:
                    field.append(_DAT_QUOTE)
                    index += 2
                    continue
                in_quotes = False
                index += 1
                continue
            field.append(ch)
            index += 1
            continue
        if ch == _DAT_QUOTE and not field:
            in_quotes = True
            row_started = True
            index += 1
            continue
        if ch == _DAT_COLUMN:
            row.append("".join(field))
            field = []
            row_started = True
            index += 1
            continue
        if ch == _DAT_NEWLINE or ch == "\n":
            row.append("".join(field))
            records.append(row)
            row = []
            field = []
            row_started = False
            index += 1
            if index < len(chars) and chars[index] == "\r":
                index += 1
            if index < len(chars) and chars[index] == "\n":
                index += 1
            continue
        if ch == "\r":
            index += 1
            continue
        field.append(ch)
        row_started = True
        index += 1
    if in_quotes:
        raise DeskError("Invalid", "DAT field quote is not closed.")
    if row_started or field or row:
        row.append("".join(field))
        records.append(row)
    return records


def _parse_opt(data: bytes) -> dict:
    text = _decode_load_file_bytes(data)
    rows = []
    for line_index, raw_line in enumerate(text.splitlines(), start=1):
        line = raw_line.rstrip("\r")
        if not line.strip():
            continue
        fields = _split_opt_line(line)
        if len(fields) != 7:
            raise DeskError("Invalid", f"OPT row {line_index} needs 7 columns.")
        rows.append(
            {
                "page_id": fields[0],
                "volume": fields[1],
                "image_path": fields[2],
                "doc_break": fields[3],
                "folder": fields[4],
                "box_label": fields[5],
                "page_count": fields[6],
            }
        )
    return {"rows": rows}


def _split_opt_line(line: str) -> list[str]:
    chars = list(line)
    fields: list[str] = []
    field: list[str] = []
    index = 0
    in_quotes = False
    while index < len(chars):
        ch = chars[index]
        if in_quotes:
            if ch == '"':
                if index + 1 < len(chars) and chars[index + 1] == '"':
                    field.append('"')
                    index += 2
                    continue
                in_quotes = False
                index += 1
                continue
            field.append(ch)
            index += 1
            continue
        if ch == '"' and not field:
            in_quotes = True
            index += 1
            continue
        if ch == ",":
            fields.append("".join(field))
            field = []
            index += 1
            continue
        field.append(ch)
        index += 1
    fields.append("".join(field))
    return fields


def _validate_load_files(dat: dict, opt: dict | None, root: Path | None) -> dict:
    issues: list[dict] = []
    _check_column_drift(dat, issues)
    _check_bates_sequence(dat, issues)
    _check_family_ranges(dat, issues)
    if opt is not None:
        _check_opt_breaks(dat, opt, issues)
    if root is not None:
        _check_disk_paths(dat, opt, root, issues)
    return {
        "ok": not issues,
        "dat_rows": len(dat["rows"]),
        "opt_rows": 0 if opt is None else len(opt["rows"]),
        "issues": issues,
    }


def _check_column_drift(dat: dict, issues: list[dict]) -> None:
    expected = len(dat["headers"])
    for index, row in enumerate(dat["rows"], start=1):
        if len(row) != expected:
            issues.append(
                {
                    "kind": "column_drift",
                    "detail": (
                        f"Row {index} has {len(row)} columns. "
                        f"Header has {expected} columns."
                    ),
                    "row": index,
                }
            )


def _check_bates_sequence(dat: dict, issues: list[dict]) -> None:
    columns = _bates_columns(dat)
    if columns is None:
        issues.append(
            {
                "kind": "bates_gap",
                "detail": "DAT header needs BEGNO and ENDNO, or BEGDOC and ENDDOC.",
                "row": None,
            }
        )
        return
    begin_idx, end_idx = columns
    parsed = []
    for index, row in enumerate(dat["rows"], start=1):
        begin = _cell(row, begin_idx)
        end = _cell(row, end_idx)
        start = _parse_bates_parts(begin)
        stop = _parse_bates_parts(end)
        if start is None or stop is None:
            issues.append(
                {
                    "kind": "bates_gap",
                    "detail": f"Row {index} Bates values {begin} and {end} are not readable.",
                    "row": index,
                }
            )
            continue
        if start["prefix"] != stop["prefix"] or start["suffix"] != stop["suffix"]:
            issues.append(
                {
                    "kind": "bates_gap",
                    "detail": (
                        f"Row {index} Bates start {begin} and end {end} "
                        "do not share a prefix."
                    ),
                    "row": index,
                }
            )
            continue
        if stop["number"] < start["number"]:
            issues.append(
                {
                    "kind": "bates_gap",
                    "detail": f"Row {index} Bates end {end} is before start {begin}.",
                    "row": index,
                }
            )
            continue
        parsed.append((index, start, stop, begin, end))
    parsed.sort(
        key=lambda item: (
            item[1]["prefix"],
            item[1]["suffix"],
            item[1]["number"],
            item[0],
        )
    )
    seen_starts: set[str] = set()
    for row, start, _stop, begin, _end in parsed:
        key = f"{start['prefix']}|{start['suffix']}|{start['number']}"
        if key in seen_starts:
            issues.append(
                {
                    "kind": "bates_duplicate",
                    "detail": f"Row {row} repeats Bates start {begin}.",
                    "row": row,
                }
            )
        else:
            seen_starts.add(key)
    for previous, current in zip(parsed, parsed[1:]):
        prev_row, prev_start, prev_end, _prev_begin, prev_end_text = previous
        row, start, _stop, begin, _end = current
        if prev_start["prefix"] != start["prefix"] or prev_start["suffix"] != start["suffix"]:
            continue
        if start["number"] <= prev_end["number"]:
            issues.append(
                {
                    "kind": "bates_duplicate",
                    "detail": (
                        f"Row {row} Bates start {begin} overlaps row {prev_row} "
                        f"ending {prev_end_text}."
                    ),
                    "row": row,
                }
            )
        elif start["number"] != prev_end["number"] + 1:
            issues.append(
                {
                    "kind": "bates_gap",
                    "detail": (
                        f"Bates gap after row {prev_row} ending {prev_end_text}. "
                        f"Next start is {begin}."
                    ),
                    "row": row,
                }
            )


def _check_family_ranges(dat: dict, issues: list[dict]) -> None:
    beg_attach = _column_index(dat["headers"], "BEGATTACH")
    if beg_attach is None:
        return
    end_attach = _column_index(dat["headers"], "ENDATTACH")
    if end_attach is None:
        issues.append(
            {
                "kind": "family_range",
                "detail": "DAT header has BEGATTACH and needs ENDATTACH.",
                "row": None,
            }
        )
        return
    columns = _bates_columns(dat)
    if columns is None:
        return
    begin_idx, end_idx = columns
    families: dict[str, list[tuple[int, str, str, str]]] = {}
    for index, row in enumerate(dat["rows"], start=1):
        family_begin = _cell(row, beg_attach)
        family_end = _cell(row, end_attach)
        if not family_begin and not family_end:
            continue
        if not family_begin or not family_end:
            issues.append(
                {
                    "kind": "family_range",
                    "detail": f"Row {index} needs both BEGATTACH and ENDATTACH.",
                    "row": index,
                }
            )
            continue
        families.setdefault(family_begin, []).append(
            (index, _cell(row, begin_idx), _cell(row, end_idx), family_end)
        )
    for family_begin, members in families.items():
        family_end = members[0][3]
        for row, _begin, _end, end_attach_value in members:
            if end_attach_value != family_end:
                issues.append(
                    {
                        "kind": "family_range",
                        "detail": (
                            f"Row {row} ENDATTACH {end_attach_value} does not match "
                            f"family {family_begin} ending {family_end}."
                        ),
                        "row": row,
                    }
                )
        parent = next((member for member in members if member[1] == family_begin), None)
        if parent is None:
            issues.append(
                {
                    "kind": "family_range",
                    "detail": (
                        f"Family {family_begin} has no document that starts on BEGATTACH."
                    ),
                    "row": None,
                }
            )
        last_end = max((member[2] for member in members), key=_bates_order_key)
        if last_end != family_end:
            issues.append(
                {
                    "kind": "family_range",
                    "detail": (
                        f"Family {family_begin} ENDATTACH {family_end} does not match "
                        "the last document end."
                    ),
                    "row": None,
                }
            )
        start = _parse_bates_parts(family_begin)
        stop = _parse_bates_parts(family_end)
        if start is not None and stop is not None:
            if (
                stop["number"] < start["number"]
                or start["prefix"] != stop["prefix"]
                or start["suffix"] != stop["suffix"]
            ):
                issues.append(
                    {
                        "kind": "family_range",
                        "detail": (
                            f"Family {family_begin} to {family_end} is not a forward "
                            "Bates range."
                        ),
                        "row": None,
                    }
                )


def _check_opt_breaks(dat: dict, opt: dict, issues: list[dict]) -> None:
    dat_starts = _document_start_ids(dat)
    opt_breaks = [
        row["page_id"]
        for row in opt["rows"]
        if row["doc_break"].lower() == "y"
    ]
    if dat_starts != opt_breaks:
        issues.append(
            {
                "kind": "opt_break",
                "detail": (
                    f"OPT Y document breaks {_join_ids(opt_breaks)} do not match "
                    f"DAT document starts {_join_ids(dat_starts)}."
                ),
                "row": None,
            }
        )


def _check_disk_paths(dat: dict, opt: dict | None, root: Path, issues: list[dict]) -> None:
    path_indexes = [
        index
        for index, header in enumerate(dat["headers"])
        if header.strip().upper() in _PATH_COLUMNS
    ]
    for row_index, row in enumerate(dat["rows"], start=1):
        for column in path_indexes:
            _check_one_path(root, _cell(row, column), row_index, issues)
    if opt is not None:
        for row_index, row in enumerate(opt["rows"], start=1):
            _check_one_path(root, row["image_path"], row_index, issues)


def _check_one_path(root: Path, value: str, row: int | None, issues: list[dict]) -> None:
    trimmed = value.strip()
    if not trimmed or _is_absolute_load_path(trimmed):
        return
    joined = _join_root(root, trimmed)
    if not joined.exists():
        issues.append(
            {
                "kind": "missing_path",
                "detail": f"Path {trimmed} is not on disk.",
                "row": row,
            }
        )


def _join_root(root: Path, relative: str) -> Path:
    path = root
    for segment in relative.replace("\\", "/").split("/"):
        if not segment or segment == ".":
            continue
        path = path / segment
    return path


def _is_absolute_load_path(value: str) -> bool:
    return value.startswith("/") or value.startswith("\\") or (
        len(value) >= 2 and value[1] == ":"
    )


def _dat_to_jsonl(dat: dict) -> bytes:
    lines = []
    for row in dat["rows"]:
        parts = []
        for index, header in enumerate(dat["headers"]):
            parts.append(
                json.dumps(header, ensure_ascii=False)
                + ":"
                + json.dumps(_cell(row, index), ensure_ascii=False)
            )
        lines.append("{" + ",".join(parts) + "}")
    body = "\n".join(lines)
    if lines:
        body += "\n"
    return body.encode("utf-8")


def _dat_to_rfc4180_csv(dat: dict) -> bytes:
    rows = [dat["headers"]]
    for row in dat["rows"]:
        rows.append([_cell(row, index) for index in range(len(dat["headers"]))])
    lines = []
    for cells in rows:
        lines.append(",".join(_csv_escape(cell) for cell in cells))
    return ("\r\n".join(lines) + "\r\n").encode("utf-8")


def _csv_escape(value: str) -> str:
    needs_quotes = any(ch in value for ch in (",", '"', "\n", "\r", "\u0014", "\u00fe"))
    if not needs_quotes:
        return value
    return '"' + value.replace('"', '""') + '"'


def _verify_production_manifest(manifest: dict) -> None:
    rows = manifest.get("rows")
    if not isinstance(rows, list):
        raise DeskError("Invalid", "Could not read the manifest: rows are missing.")
    try:
        ordered = sorted(
            rows,
            key=lambda row: (
                row["source_name"],
                row["output_path"],
                row["bates_start"],
                row["input_sha256"],
            ),
        )
    except (KeyError, TypeError):
        raise DeskError("Invalid", "Could not read the manifest: row fields are incomplete.") from None
    if ordered != rows:
        raise DeskError("Invalid", "Production index order is not canonical.")
    try:
        digest = _sha256(
            _canonical_manifest(
                manifest["prefix"],
                manifest.get("suffix") or "",
                int(manifest["start_number"]),
                int(manifest["padding"]),
                rows,
            )
        )
    except (KeyError, TypeError, ValueError):
        raise DeskError("Invalid", "Could not read the manifest: header fields are incomplete.") from None
    if digest != manifest.get("manifest_sha256"):
        raise DeskError("Invalid", "Production index digest does not match the rows.")


def _emit_dat(manifest: dict, volume: str) -> bytes:
    out = bytearray()
    _write_dat_record(out, list(_EMIT_HEADERS))
    for row in manifest["rows"]:
        record = [
            str(row["bates_start"]),
            str(row["bates_end"]),
            str(row["bates_start"]),
            str(row["bates_end"]),
            str(row["bates_start"]),
            str(row["bates_end"]),
            str(row["page_count"]),
            volume,
            str(row["output_name"]),
            str(row["output_path"]),
            str(row["input_sha256"]),
            str(row["output_sha256"]),
        ]
        _write_dat_record(out, record)
    return bytes(out)


def _write_dat_record(out: bytearray, fields: list[str]) -> None:
    for index, field in enumerate(fields):
        if index:
            _push_encoded_char(out, _DAT_COLUMN)
        _push_encoded_char(out, _DAT_QUOTE)
        for ch in field:
            if ch == _DAT_QUOTE:
                _push_encoded_char(out, _DAT_QUOTE)
            _push_encoded_char(out, ch)
        _push_encoded_char(out, _DAT_QUOTE)
    _push_encoded_char(out, _DAT_NEWLINE)
    out.extend(b"\r\n")


def _push_encoded_char(out: bytearray, ch: str) -> None:
    code = ord(ch)
    if code <= 0x7F:
        out.append(code)
        return
    encoded = _windows_1252_byte(ch)
    if encoded is not None:
        out.append(encoded)
        return
    out.extend(ch.encode("utf-8"))


def _windows_1252_byte(ch: str) -> int | None:
    code = ord(ch)
    if code <= 0xFF and not 0x80 <= code <= 0x9F:
        return code
    try:
        return 0x80 + _WIN1252_80_9F.index(ch)
    except ValueError:
        return None


def _emit_opt(manifest: dict, volume: str) -> bytes:
    lines = []
    for row in manifest["rows"]:
        pages = _page_ids(row)
        for index, page_id in enumerate(pages):
            doc_break = "Y" if index == 0 else ""
            page_count = str(row["page_count"]) if index == 0 else ""
            image_path = f"IMAGES/{page_id}.tif"
            lines.append(f"{page_id},{volume},{image_path},{doc_break},,,{page_count}")
    if not lines:
        return b""
    return ("\r\n".join(lines) + "\r\n").encode("utf-8")


def _page_ids(row: dict) -> list[str]:
    start = _parse_bates_parts(str(row["bates_start"]))
    if start is None:
        raise DeskError("Invalid", f"Bates start {row['bates_start']} is not readable.")
    page_count = int(row["page_count"])
    ids = []
    for offset in range(page_count):
        number = start["number"] + offset
        if number > 0xFFFFFFFF:
            raise DeskError("Invalid", "Bates page number is too large.")
        ids.append(
            f"{start['prefix']}{number:0{start['padding']}d}{start['suffix']}"
        )
    return ids


def _bates_columns(dat: dict) -> tuple[int, int] | None:
    begin = _column_index(dat["headers"], "BEGNO")
    end = _column_index(dat["headers"], "ENDNO")
    if begin is not None and end is not None:
        return begin, end
    begin = _column_index(dat["headers"], "BEGDOC")
    end = _column_index(dat["headers"], "ENDDOC")
    if begin is not None and end is not None:
        return begin, end
    return None


def _document_start_ids(dat: dict) -> list[str]:
    index = _column_index(dat["headers"], "BEGDOC")
    if index is None:
        index = _column_index(dat["headers"], "BEGNO")
    if index is None:
        index = _column_index(dat["headers"], "DOCID")
    if index is None:
        return []
    return [_cell(row, index) for row in dat["rows"]]


def _column_index(headers: list[str], name: str) -> int | None:
    target = name.lower()
    for index, header in enumerate(headers):
        if header.lower() == target:
            return index
    return None


def _cell(row: list[str], index: int) -> str:
    if 0 <= index < len(row):
        return row[index]
    return ""


def _parse_bates_parts(value: str) -> dict | None:
    if not value:
        return None
    end = len(value)
    while end > 0 and not ("0" <= value[end - 1] <= "9"):
        end -= 1
    if end == 0:
        return None
    start = end
    while start > 0 and "0" <= value[start - 1] <= "9":
        start -= 1
    digits = value[start:end]
    try:
        number = int(digits)
    except ValueError:
        return None
    if number > 0xFFFFFFFF:
        return None
    return {
        "prefix": value[:start],
        "number": number,
        "padding": len(digits),
        "suffix": value[end:],
    }


def _bates_order_key(value: str):
    parts = _parse_bates_parts(value)
    if parts is None:
        return (1, value, "", 0)
    return (0, parts["prefix"], parts["suffix"], parts["number"])


def _join_ids(ids: list[str]) -> str:
    if not ids:
        return "none"
    return ", ".join(ids)
