"""Issue v1.0.1 offline evaluation keys.

This script signs with Ed25519. The shipped v1.0.0 script on master signs with HMAC-SHA256 and keeps the first 8 bytes of that tag.
Author: Alan Woodyard.
"""

import json
import base64
import binascii
import os
from datetime import datetime, timezone, timedelta

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

SEED_ENV = "AP_MULTITOOL_ED25519_SEED"


def load_signing_seed() -> bytes:
    raw = os.environ.get(SEED_ENV)
    if raw is None or not raw.strip():
        raise SystemExit(
            f"error: {SEED_ENV} is missing. "
            "Set it to a 32-byte Ed25519 seed encoded as hex or base64."
        )
    token = "".join(raw.split())
    seed = _decode_seed(token)
    if len(seed) != 32:
        raise SystemExit(
            f"error: {SEED_ENV} decoded to {len(seed)} bytes; expected 32."
        )
    return seed


def _decode_seed(token: str) -> bytes:
    if len(token) == 64 and all(c in "0123456789abcdefABCDEF" for c in token):
        try:
            return bytes.fromhex(token)
        except ValueError as exc:
            raise SystemExit(f"error: {SEED_ENV} is not valid hex: {exc}") from exc
    try:
        return base64.b64decode(token, validate=True)
    except (binascii.Error, ValueError) as exc:
        raise SystemExit(
            f"error: {SEED_ENV} must be hex or standard base64 for a 32-byte seed ({exc})."
        ) from exc


def issue_key(seat_id: str, days_valid: int = 14) -> str:
    issued_at = datetime.now(timezone.utc)
    expires_at = issued_at + timedelta(days=days_valid)
    payload = {
        "v": 1,
        "type": "trial",
        "seat": seat_id,
        "iat": issued_at.strftime("%Y-%m-%d"),
        "exp": expires_at.strftime("%Y-%m-%d"),
    }
    raw = json.dumps(payload, separators=(",", ":"), sort_keys=True).encode("utf-8")
    signature = Ed25519PrivateKey.from_private_bytes(load_signing_seed()).sign(raw)
    token = raw + b"." + signature
    b32 = base64.b32encode(token).decode("ascii").rstrip("=")
    return "-".join(b32[i : i + 5] for i in range(0, len(b32), 5))


if __name__ == "__main__":
    print("=== AP-Multitool v1.0.1 Evaluation Keys ===")
    for i in range(1, 6):
        seat = f"ALPHA-{i:02d}"
        key = issue_key(seat, 14)
        expires = (datetime.now(timezone.utc) + timedelta(days=14)).strftime("%Y-%m-%d")
        print(f"{seat} (Expires: {expires}): {key}")
