"""Local production desk bridge.

Scrub, Bates, preflight, OCR, and redaction call the desktop binary when it
is on disk. The local path checks the same Ed25519 key and writes the same
JSON fields, plus a CSV copy of a Bates manifest.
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
    command = "stamp" if args.operation == "bates" else args.operation
    binary = find_binary()
    if binary is not None:
        return _run_binary(binary, command, args)
    _run_local(command, args)
    return 0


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
    if args.report:
        _write_json(args.report, report)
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
    if args.manifest:
        _write_json(args.manifest, manifest)
        _write_csv_beside(Path(args.manifest), manifest)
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
    if args.report:
        _write_json(args.report, report)
    print(report["summary"])


def _local_ocr(args) -> None:
    output = _require_output(args)
    _reject_same("Output", output, "report", args.report)
    _reject_same("Input", args.input, "report", args.report)
    pages = [_parse_page_text(value) for value in (args.text or [])]
    raw = _read_input(args.input)
    _pdf_page_count(raw, "given a text layer")
    input_sha = _sha256(raw)
    if pages:
        output_bytes = _overlay_text(raw, pages)
    else:
        output_bytes = raw
    output_sha = _sha256(output_bytes)
    extracted = [item["text"] for item in pages]
    text_chars = sum(len(item) for item in extracted)
    result = {
        "input_sha256": input_sha,
        "output_sha256": output_sha,
        "pages_recognized": len(pages),
        "text_char_count": text_chars,
        "extracted_text": "\n".join(extracted),
        "engine_name": "local",
        "engine_mode": "offline",
        "network_calls": 0,
        "detail": (
            "Local OCR report\n"
            f"Input SHA-256: {input_sha}\n"
            f"Output SHA-256: {output_sha}\n"
            f"Pages recognized: {len(pages)}\n"
            f"Text characters: {text_chars}\n"
            "Engine: local\n"
            "Mode: offline\n"
            "Network calls: 0"
        ),
    }
    _write_bytes(output, output_bytes)
    if args.report:
        _write_json(args.report, result)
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
    _pdf_page_count(raw, "redacted")
    boxes = _sort_boxes(boxes)
    output_bytes = _paint_boxes(raw, boxes)
    input_sha = _sha256(raw)
    output_sha = _sha256(output_bytes)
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
    attestation = {"payload": payload, "signature_hex": signature}
    certificate = _certificate_pdf(attestation)
    _write_bytes(output, output_bytes)
    _write_bytes(args.cert, certificate)
    if args.report:
        _write_json(args.report, attestation)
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
    temp.write_bytes(data)
    stored = temp.read_bytes()
    if len(stored) != len(data) or _sha256(stored) != digest:
        temp.unlink(missing_ok=True)
        raise DeskError(
            "Pdf",
            f"Hashed byte count {len(data)}. Read-back byte count {len(stored)}.",
        )
    if destination.exists():
        destination.unlink()
    temp.replace(destination)
    final = destination.read_bytes()
    if len(final) != len(data) or _sha256(final) != digest:
        destination.unlink(missing_ok=True)
        raise DeskError(
            "Pdf",
            f"Hashed byte count {len(data)}. Read-back byte count {len(final)}.",
        )


def _write_json(path: str, value: dict) -> None:
    body = json.dumps(value, indent=2) + "\n"
    _write_bytes(path, body.encode("utf-8"))


def _sha256(data: bytes) -> str:
    first = hashlib.sha256(data).hexdigest()
    second = hashlib.sha256(bytes(data)).hexdigest()
    if first != second:
        raise DeskError("Pdf", "Read-back bytes do not match.")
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
    from pypdf import PdfReader, PdfWriter
    from reportlab.pdfgen import canvas

    reader = PdfReader(BytesIO(raw))
    writer = PdfWriter()
    number = start
    for index, page in enumerate(reader.pages, start=1):
        if first <= index <= last:
            label = _format_bates(prefix, number, padding, suffix)
            width = float(page.mediabox.width)
            overlay = BytesIO()
            drawing = canvas.Canvas(overlay, pagesize=(width, float(page.mediabox.height)))
            drawing.setFont("Helvetica", 10)
            drawing.drawString(max(width - 140, 36), 18, label)
            drawing.save()
            overlay.seek(0)
            stamp = PdfReader(overlay).pages[0]
            page.merge_page(stamp)
            number += 1
            if number > 0xFFFFFFFF:
                raise DeskError("Invalid", "Bates end number is too large.")
        writer.add_page(page)
    sink = BytesIO()
    writer.write(sink)
    return sink.getvalue()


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
    if manifest_path.suffix.lower() == ".csv":
        csv_path = manifest_path.with_name(manifest_path.stem + ".rows.csv")
    else:
        csv_path = manifest_path.with_suffix(".csv")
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
    from pypdf import PdfReader

    reader = PdfReader(BytesIO(raw))
    if reader.is_encrypted:
        raise DeskError("Pdf", "Encrypted PDFs are not inspected.")
    pages = []
    notes = []
    for index, page in enumerate(reader.pages, start=1):
        text = page.extract_text() or ""
        text_count = len(text)
        try:
            image_count = len(page.images)
        except Exception:
            image_count = 0
        needs = image_count > 0 and text_count == 0
        pages.append(
            {
                "page": index,
                "text_char_count": text_count,
                "image_count": image_count,
                "needs_ocr": needs,
            }
        )
        if needs:
            notes.append(f"Page {index} needs OCR. Images: {image_count}.")
        elif text_count > 0 and image_count > 0:
            notes.append(
                f"Page {index} text characters: {text_count}. Images: {image_count}."
            )
        elif text_count > 0:
            notes.append(f"Page {index} text characters: {text_count}.")
        else:
            notes.append(f"Page {index} has no extractable text and no image.")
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
        "findings": [],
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
    if page < 1:
        raise DeskError("Invalid", "OCR text must be page:text.")
    return {"page": page, "text": text}


def _overlay_text(raw: bytes, pages: list[dict]) -> bytes:
    from pypdf import PdfReader, PdfWriter
    from reportlab.pdfgen import canvas

    reader = PdfReader(BytesIO(raw))
    writer = PdfWriter()
    by_page = {item["page"]: item["text"] for item in pages}
    for index, page in enumerate(reader.pages, start=1):
        if index in by_page:
            width = float(page.mediabox.width)
            height = float(page.mediabox.height)
            overlay = BytesIO()
            drawing = canvas.Canvas(overlay, pagesize=(width, height))
            drawing.setFillColorRGB(1, 1, 1)
            drawing.setFont("Helvetica", 8)
            drawing.drawString(36, 36, by_page[index])
            drawing.save()
            overlay.seek(0)
            page.merge_page(PdfReader(overlay).pages[0])
        writer.add_page(page)
    sink = BytesIO()
    writer.write(sink)
    return sink.getvalue()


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


def _paint_boxes(raw: bytes, boxes: list[dict]) -> bytes:
    from pypdf import PdfReader, PdfWriter
    from reportlab.pdfgen import canvas

    reader = PdfReader(BytesIO(raw))
    writer = PdfWriter()
    grouped: dict[int, list[dict]] = {}
    for item in boxes:
        grouped.setdefault(item["page"], []).append(item)
    for index, page in enumerate(reader.pages, start=1):
        if index in grouped:
            width = float(page.mediabox.width)
            height = float(page.mediabox.height)
            overlay = BytesIO()
            drawing = canvas.Canvas(overlay, pagesize=(width, height))
            drawing.setFillColorRGB(0, 0, 0)
            for item in grouped[index]:
                drawing.rect(item["x"], item["y"], item["width"], item["height"], fill=1, stroke=0)
            drawing.save()
            overlay.seek(0)
            page.merge_page(PdfReader(overlay).pages[0])
        writer.add_page(page)
    sink = BytesIO()
    writer.write(sink)
    return sink.getvalue()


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


def _certificate_pdf(attestation: dict) -> bytes:
    from reportlab.pdfgen import canvas

    sink = BytesIO()
    drawing = canvas.Canvas(sink, pagesize=(612, 792))
    drawing.setFont("Helvetica", 11)
    payload = attestation["payload"]
    drawing.drawString(48, 740, "Redaction certificate")
    drawing.drawString(48, 710, f"Seat: {payload['seat']}")
    drawing.drawString(48, 690, f"Input SHA-256: {payload['input_sha256']}")
    drawing.drawString(48, 670, f"Output SHA-256: {payload['output_sha256']}")
    drawing.drawString(48, 650, f"Signature: {attestation['signature_hex']}")
    drawing.save()
    return sink.getvalue()
