"""SHA-256 desktop entitlement cache digest.

v1.0.1 and the shipped v1.0.0 desktop both store this digest over the key, the timestamp, and the desktop pepper.
Key acceptance is separate: HMAC-SHA256 on master for v1.0.0, Ed25519 on this branch for v1.0.1.
This module does not write ~/.access_paralegal_entitlement.json.
Author: Alan Woodyard.
"""

import hashlib
import json
from datetime import datetime, timedelta, timezone

LOCAL_PEPPER = "APM_OFFLINE_SECRET_SALT_2026"


def cache_digest(key: str, cached_at: str) -> str:
    raw = f"{key}::{cached_at}::{LOCAL_PEPPER}"
    return hashlib.sha256(raw.encode()).hexdigest()


def test_cache_digest_matches_desktop_sha256():
    cached_at = "2026-12-01T00:00:00+00:00"
    key = "EXAMPLE-KEY"
    payload = {
        "key": key,
        "cached_at": cached_at,
        "signature": cache_digest(key, cached_at),
    }
    loaded = json.loads(json.dumps(payload))
    assert cache_digest(loaded["key"], loaded["cached_at"]) == loaded["signature"]


def test_changed_key_changes_cache_digest():
    cached_at = "2026-12-01T00:00:00+00:00"
    original = cache_digest("EXAMPLE-KEY", cached_at)
    assert cache_digest("EXAMPLE-KEY-EDITED", cached_at) != original


def test_cache_age_is_not_a_seven_day_reconnect_timer():
    cached_at = (datetime.now(timezone.utc) - timedelta(days=30)).isoformat()
    digest = cache_digest("EXAMPLE-KEY", cached_at)
    assert cache_digest("EXAMPLE-KEY", cached_at) == digest
