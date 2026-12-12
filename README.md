# AP Multitool

[![Namespace](https://img.shields.io/badge/namespace-Access--Paralegal--Software-1B4F72)](https://alanwoodyard.com)
[![Stack](https://img.shields.io/badge/stack-Rust_Slint_%2B_Python_ap-1A5276)](https://alanwoodyard.com)
[![IP](https://img.shields.io/badge/IP-source__available_%7C_All_Rights_Reserved-6C3483)](https://alanwoodyard.com)

[Alan Woodyard](https://alanwoodyard.com)

## System Role

AP Multitool is the legal discovery and Bates numbering engine. It compiles emails, Word documents, and spreadsheets into production PDFs and stamps Bates serials on those pages. The work is air-gapped: the matter stays on the machine that runs the tool.

Registered tagline: air-gapped legal discovery compiler and Bates stamp workbench. Harvest maturity: working core (16,089 implementation LOC, 5,055 test LOC). The Loft's Bates ledger, audit logs, and queue ordering were absorbed into this repository.

## Audited Architecture & Runtime

uv workspace: `packages/ap-core`, `packages/doc-chameleon`, `apps/cli`, `apps/desktop`.

| Component | Stack |
| --- | --- |
| `apps/desktop-slint` | Rust 2021 binary `ap-desktop-slint` v1.0.1, Slint UI, `lopdf`, offline Ed25519 license check |
| `apps/cli` | Python console script `ap` → `ap_cli.main:main` (`click`, `rich`, argparse in `main.py`) |
| `packages/ap-core` | `pypdf`, `pikepdf`, `reportlab`, `python-docx`, `openpyxl`, `cryptography`, `html2text` |
| `packages/doc-chameleon` | `doc-chameleon` CLI 0.8.0 for document conversion |
| `apps/desktop` | PySide6 desktop (`gui_apmultitool_qt.py`), beside the Slint binary |

`lopdf` is the Rust PDF path inside `ap-desktop-slint` v1.0.1. The Python CLI is the headless production path: merge, convert, stamp. `rayon` is named in the catalog stack for parallel page work on the native side. The desktop workstation verifies an Ed25519 license key on this computer. The Python CLI calls `enforce_offline_license_gate` before dispatch.

## CLI / API Surface

Global flags on `ap`: `-v/--verbose`, `--silent` / `-q/--quiet`, `--json`, `--log-level {DEBUG,INFO,WARNING,ERROR}`, `--version`.

```text
ap email-to-pdf -i mail.eml -o out/ [--output-name NAME] [--no-attachments] [--grayscale]
ap merge -i <files-or-folders...> -o out/ [--output-name NAME] [--grayscale] [--dry-run]
ap docx-to-pdf -i document.docx -o out/ [--output-name NAME]
ap xlsx-to-pdf -i sheet.xlsx -o out/ [--output-name NAME]
ap bates -i document.pdf -o out/ [--prefix PROD] [--sep -] [--start-number 1] [--padding 7]
    [--position "Bottom Right"] [--font-name Helvetica] [--font-size 10] [--no-shrink] [--dry-run]
ap support-bundle [-o <dir>]
```

Bates placement choices: Bottom Right, Bottom Center, Top Center, Top Right, Top Left, Bottom Left. Default padding is 7. Default separator is `-`.

`doc-chameleon` is a second console script for format conversion samples. The only HTTP route harvested in this tree is `GET /Rotate` on a portal page, not a production API. The desktop binary is `ap-desktop-slint`.

## Operational Boundaries

Source-available. License posture: Proprietary / source-available (All Rights Reserved). Copyright 2026 Alan Woodyard / Access Paralegal Software. Visibility in the fleet catalog is `source_available`. The v1.0.1 desktop public key is compiled into the workstation. The Ed25519 signing seed is not stored in this repository.

Air gap: production PDFs, Bates plans, and support bundles are written to local directories. `--dry-run` prints the merge or Bates plan without writing. `--grayscale` exists for PACER-style email output. The offline license gate runs before an operation. Do not point this CLI at a remote matter store.

The Loft is archived and is not the live Bates engine. Queue ordering and audit-log behavior that used to live there now live in this repository's docs and core.

## Release Integrity & Local Verification

Author: [Alan Woodyard](https://alanwoodyard.com). Copyright 2026 Alan Woodyard / Access Paralegal Software. All Rights Reserved. The license text is [`LICENSE`](./LICENSE).

AP-Multitool is a local document preparation utility. It makes no claim of e-discovery certification or court approval.

### Shipped v1.0.0

The shipped release is v1.0.0 on `master`. That desktop build checks a Base32 key. Decoded bytes are a UTF-8 JSON payload, a `.` byte, and the first 8 bytes of an HMAC-SHA256 tag. On `master`, `scripts/generate_eval_keys.py` issues those keys. Activation stores a local SHA-256 over the key, the timestamp, and the desktop pepper at `~/.access_paralegal_entitlement.json`. Sizes and digests for the shipped Windows x64 workstation, CLI, and zip are in [`RELEASE_VERIFICATION.md`](./RELEASE_VERIFICATION.md).

### v1.0.1 on this branch

This branch is v1.0.1 Ed25519 work. It is not the shipped v1.0.0 release. The desktop check on this branch verifies a 64-byte Ed25519 signature. The sections below describe this branch only.

### Ed25519 licensing (v1.0.1)

The desktop workstation checks license keys offline with Ed25519. The 32-byte public key lives in `apps/desktop-slint/src/licensing.rs`. Issue evaluation keys only after setting `AP_MULTITOOL_ED25519_SEED` to a 32-byte seed encoded as hex or base64:

```powershell
.\.venv\Scripts\python.exe scripts\generate_eval_keys.py
```

Do not commit the seed, printed keys, or any private key file.

A key is Base32 text. Decoded bytes are a UTF-8 JSON payload, a `.` byte, and a 64-byte Ed25519 signature. Issued payload fields are `v`, `type`, `seat`, `iat`, and `exp`. The checker requires `v` to be 1, `type` to be `trial`, `founder`, or `commercial`, a seat of 1 to 64 characters, and an `exp` date. It does not read `iat`. The checker ignores spaces and hyphens, then compares uppercase text. A key past its `exp` date is rejected. The `exp` date itself still verifies.

Activation writes `~/.access_paralegal_entitlement.json`. Later checks recompute a local SHA-256 over the stored key, the timestamp, and the compiled desktop pepper. That check does not open a socket. The purchase page opens only when the operator clicks it.

The Python CLI gate is a separate path. `enforce_offline_license_gate` calls `evaluate_offline_access()` in `packages/ap-core/src/ap_core/licensing.py`. That path uses the local trial clock and the signed entitlement cache. `APM_LICENSE_OFFLINE_GRACE_DAYS` defaults to 7. `verify_license_online` stays a separate Python call and is not part of the desktop batch path.

### Build and checksum workflow

Checksum lines are `<lowercase sha256><two spaces><basename>`, UTF-8, no byte-order mark, and a single LF. The name is the file basename, never a drive path.

`scripts/write_sha256_sidecar.py` is the shared writer for those lines. `scripts/build_windows.ps1` calls it for `ap-multitool-v1.0.1-windows-x64.exe` and copies that line to `dist\SHA256SUMS.txt`. `scripts/build_macos.sh` calls it for `dist/apmultitool` and any `dist/APMultitool_Setup_*.dmg`. `packaging/macos/build_app.sh` calls it after `dist/APMultitool_Setup_v1.0.1.dmg` is finished, including after notarization when that step runs.

Windows, from the repository root. Build the workstation first so the copy step can see `apps\desktop-slint\target\release\ap-desktop-slint.exe`:

```powershell
cargo build --release --manifest-path apps\desktop-slint\Cargo.toml
powershell -File scripts\build_windows.ps1 -Version 1.0.1
```

`scripts/build_windows.ps1` defaults `-Version` to `1.0.1`. It runs `apps/desktop/ap_multitool.spec`, then writes:

- `dist\ap-multitool-v1.0.1-windows-x64.exe` (copied from the release binary when that name is not already in `dist`)
- `dist\ap-multitool-v1.0.1-windows-x64.exe.sha256`
- `dist\SHA256SUMS.txt` (same single checksum line)

The script clears `dist` before the PyInstaller step. Keep older binaries elsewhere if that directory still holds them.

Linux (`.github/workflows/build-linux.yml`, non-tag fallback `1.0.1`, empty channel):

- `dist/APMultitool-linux-x64-v1.0.1.tar.gz`
- `dist/APMultitool-linux-x64-v1.0.1.tar.gz.sha256`
- R2 keys `ap-multitool/linux/<basename>` and `ap-multitool/linux/<basename>.sha256` in bucket `ap-multitool-bucket`

macOS (`.github/workflows/build-macos.yml` and `packaging/macos/build_app.sh`, non-tag fallback `1.0.1`, empty channel):

- `dist/APMultitool_Setup_v1.0.1.dmg`
- `dist/APMultitool_Setup_v1.0.1.dmg.sha256`
- R2 keys `ap-multitool/macos/<basename>` and `ap-multitool/macos/<basename>.sha256` in bucket `ap-multitool-bucket`

R2 upload runs only when `R2_ACCESS_KEY_ID` is present in CI. Access keys, secret keys, and the endpoint stay in GitHub Actions secrets. Do not write them into the tree.

On a version tag, `.github/workflows/build-macos.yml` attaches `dist/APMultitool_Setup_v1.0.1.dmg` and `dist/APMultitool_Setup_v1.0.1.dmg.sha256` to the GitHub Release. `.github/workflows/build-linux.yml` attaches `dist/APMultitool-linux-x64-v1.0.1.tar.gz` and `dist/APMultitool-linux-x64-v1.0.1.tar.gz.sha256` the same way. `scripts/build_windows.ps1` writes `dist\ap-multitool-v1.0.1-windows-x64.exe` and `dist\ap-multitool-v1.0.1-windows-x64.exe.sha256` on a Windows machine. Those two workflows do not upload the Windows exe.

### Staged Windows x64 workstation

Local release build staged in gitignored `dist\`:

| Artifact | Size | SHA-256 |
| --- | --- | --- |
| `ap-multitool-v1.0.1-windows-x64.exe` | `16,472,064` bytes (`15.71 MiB`) | `c904647ef2441170cd25583d3e35e071f385c460889d7faaca8359e76c3d8384` |

The same digest is in `dist\ap-multitool-v1.0.1-windows-x64.exe.sha256` and `dist\SHA256SUMS.txt`.

### Verification commands

```powershell
Get-Content .\dist\ap-multitool-v1.0.1-windows-x64.exe.sha256
Get-FileHash -Algorithm SHA256 .\dist\ap-multitool-v1.0.1-windows-x64.exe
Get-Item .\dist\ap-multitool-v1.0.1-windows-x64.exe | Select-Object Name, Length
```

`Get-FileHash` prints uppercase hex. Compare it with the lowercase digest in the sidecar.

Linux tarball:

```bash
cd dist
sha256sum -c APMultitool-linux-x64-v1.0.1.tar.gz.sha256
```

macOS disk image:

```bash
cd dist
shasum -a 256 -c APMultitool_Setup_v1.0.1.dmg.sha256
```

## Listed prices

Author: [Alan Woodyard](https://alanwoodyard.com). Copyright 2026 Alan Woodyard / Access Paralegal Software.

The public list on https://software.accessparalegalservices.com is the v1.0.1 price list. A seat is $199 per seat per year. The prior listed seat price was $149 per seat per year. A Firm Pack is $1,199. The prior listed Firm Pack price was $499. The listed range is $149 to $199 per seat per year and $499 to $1,199 for a Firm Pack.

