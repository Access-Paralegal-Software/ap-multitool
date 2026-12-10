"""Write SHA-256 sidecars for v1.0.1 release artifacts.

Line format: lowercase hex digest, two spaces, file basename, one LF.
Encoding: UTF-8 with no byte-order mark. The name is the basename only.

Author: Alan Woodyard.
"""

from __future__ import annotations

import argparse
import hashlib
import sys
import tempfile
from pathlib import Path


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(1024 * 1024)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def checksum_line(path: Path) -> str:
    if not path.is_file():
        raise FileNotFoundError(f"Release artifact is not a file: {path}")
    return f"{sha256_file(path)}  {path.name}\n"


def require_on_disk(path: Path, raw: bytes) -> None:
    written = path.read_bytes()
    if written != raw or written.startswith(b"\xef\xbb\xbf") or b"\r" in written or not written.endswith(b"\n"):
        raise ValueError(f"{path.name} on disk is not the LF UTF-8 checksum line")


def write_sidecars(paths: list[Path], sums_path: Path | None = None) -> list[Path]:
    sidecars: list[Path] = []
    lines: list[str] = []
    for path in paths:
        line = checksum_line(path)
        raw = line.encode("utf-8")
        if raw.startswith(b"\xef\xbb\xbf") or b"\r" in raw or not raw.endswith(b"\n") or raw.count(b"\n") != 1:
            raise ValueError(f"Checksum line for {path.name} is not a single LF line of UTF-8 without a BOM")
        sidecar = path.parent / f"{path.name}.sha256"
        sidecar.write_bytes(raw)
        require_on_disk(sidecar, raw)
        sidecars.append(sidecar)
        lines.append(line)
    if sums_path is not None:
        blob = "".join(lines).encode("utf-8")
        sums_path.write_bytes(blob)
        require_on_disk(sums_path, blob)
    return sidecars


def self_check() -> None:
    with tempfile.TemporaryDirectory() as raw_dir:
        root = Path(raw_dir)
        windows = root / "ap-multitool-v1.0.1-windows-x64.exe"
        macos = root / "APMultitool_Setup_v1.0.1.dmg"
        windows.write_bytes(b"windows-v1.0.1")
        macos.write_bytes(b"macos-v1.0.1")
        sums = root / "SHA256SUMS.txt"
        sidecars = write_sidecars([windows, macos], sums_path=sums)
        for sidecar, source in zip(sidecars, [windows, macos], strict=True):
            data = sidecar.read_bytes()
            if data.startswith(b"\xef\xbb\xbf"):
                raise SystemExit("sidecar has a UTF-8 BOM")
            if b"\r" in data or not data.endswith(b"\n") or data.count(b"\n") != 1:
                raise SystemExit("sidecar is not a single LF line")
            digest, sep, name = data.decode("utf-8").partition("  ")
            if sep != "  " or name != f"{source.name}\n":
                raise SystemExit("sidecar name or spacing is wrong")
            if digest != sha256_file(source) or digest != digest.lower() or len(digest) != 64:
                raise SystemExit("sidecar digest does not match the file")
        sums_data = sums.read_bytes()
        if sums_data.startswith(b"\xef\xbb\xbf") or b"\r" in sums_data or sums_data.count(b"\n") != 2:
            raise SystemExit("sums file is not two LF lines of UTF-8 without a BOM")
    print("SHA-256 sidecar self-check passed.")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Write SHA-256 sidecars for release artifacts.")
    parser.add_argument("paths", nargs="*", type=Path)
    parser.add_argument(
        "--also-sums",
        type=Path,
        help="Also write the same checksum lines to this file.",
    )
    parser.add_argument(
        "--self-check",
        action="store_true",
        help="Check LF, basename, and no-BOM output on temporary Windows and macOS names.",
    )
    args = parser.parse_args(argv)
    if args.self_check:
        self_check()
        if not args.paths:
            return 0
    if not args.paths:
        parser.error("pass at least one artifact path, or use --self-check")
    for sidecar in write_sidecars(args.paths, sums_path=args.also_sums):
        print(sidecar)
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError) as exc:
        print(exc, file=sys.stderr)
        raise SystemExit(1) from exc
