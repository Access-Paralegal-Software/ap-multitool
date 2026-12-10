# build_windows.ps1 — Windows PyInstaller build automation script for APMultitool
# Run this from the repository root: powershell -File scripts/build_windows.ps1 [-Version 1.0.1]

param(
    [string]$Version = "1.0.1"
)

function Test-Sha256SidecarBytes {
    param(
        [byte[]]$Bytes,
        [string]$Basename
    )
    if ($null -eq $Bytes -or [string]::IsNullOrEmpty($Basename) -or $Bytes.Length -lt 67) {
        return $false
    }
    $hasBom = ($Bytes.Length -ge 3 -and $Bytes[0] -eq 239 -and $Bytes[1] -eq 187 -and $Bytes[2] -eq 191)
    $hasCr = $false
    $lfCount = 0
    foreach ($b in $Bytes) {
        if ($b -eq 13) { $hasCr = $true }
        if ($b -eq 10) { $lfCount++ }
    }
    $endsWithLf = ($Bytes[$Bytes.Length - 1] -eq 10)
    if ($hasBom -or $hasCr -or -not $endsWithLf -or ($lfCount -ne 1)) {
        return $false
    }
    $text = [System.Text.Encoding]::UTF8.GetString($Bytes)
    if ($text.Length -lt 67) {
        return $false
    }
    $digest = $text.Substring(0, 64)
    if ($digest -cnotmatch '^[0-9a-f]{64}$') {
        return $false
    }
    return ($text.Substring(64) -eq "  $Basename`n")
}

Write-Host "==========================================================" -ForegroundColor Cyan
Write-Host "  APMultitool Windows Build Automation Pipeline" -ForegroundColor Cyan
Write-Host "==========================================================" -ForegroundColor Cyan

# 1. Check dependencies
Write-Host "[1/5] Checking Python environment & PyInstaller..." -ForegroundColor Yellow
$usePythonModule = $false
$pyinstallerCheck = Get-Command pyinstaller -ErrorAction SilentlyContinue
if (-not $pyinstallerCheck) {
    # Check if we can run via python -m PyInstaller
    & python -m PyInstaller --version 2>&1 | Out-Null
    if ($? -or $LASTEXITCODE -eq 0) {
        $usePythonModule = $true
        Write-Host "Found PyInstaller via 'python -m PyInstaller' module." -ForegroundColor Green
    } else {
        Write-Error "PyInstaller was not found in the current environment path or as a Python module. Please run 'pip install pyinstaller' first."
        Exit 1
    }
}

# 2. Clean build and dist caches
Write-Host "[2/5] Cleaning previous build caches..." -ForegroundColor Yellow
if (Test-Path -Path "build") {
    Remove-Item -Path "build" -Recurse -Force
}
if (Test-Path -Path "dist") {
    Remove-Item -Path "dist" -Recurse -Force
}
Write-Host "Build directories cleaned successfully." -ForegroundColor Green

# 3. Compile binaries using the spec file
Write-Host "[3/5] Running PyInstaller compilation..." -ForegroundColor Yellow
if ($usePythonModule) {
    & python -m PyInstaller apps/desktop/ap_multitool.spec --noconfirm
} else {
    & pyinstaller apps/desktop/ap_multitool.spec --noconfirm
}

if ($LASTEXITCODE -eq 0) {
    Write-Host "PyInstaller completed compilation successfully!" -ForegroundColor Green
} else {
    Write-Error "PyInstaller compilation failed."
    Exit $LASTEXITCODE
}

# 4. Verify outputs
Write-Host "[4/5] Verifying build outputs..." -ForegroundColor Yellow
$guiExe = "dist/Access_Paralegal_Multitool.exe"
$cliExe = "dist/apmultitool.exe"

$allPassed = $true
if (Test-Path -Path $guiExe) {
    Write-Host "✅ Created GUI Executable: $guiExe" -ForegroundColor Green
} else {
    Write-Host "❌ GUI Executable Missing: $guiExe" -ForegroundColor Red
    $allPassed = $false
}

if (Test-Path -Path $cliExe) {
    Write-Host "✅ Created CLI Executable: $cliExe" -ForegroundColor Green
} else {
    Write-Host "❌ CLI Executable Missing: $cliExe" -ForegroundColor Red
    $allPassed = $false
}

# 5. Checksums for the native Windows x64 release executable.
# scripts/write_sha256_sidecar.py writes "<sha256>  <basename>" as UTF-8, no BOM, one LF.
Write-Host "[5/5] Writing SHA-256 checksums..." -ForegroundColor Yellow
$releaseFileName = "ap-multitool-v${Version}-windows-x64.exe"
$releaseExe = Join-Path -Path "dist" -ChildPath $releaseFileName
$slintRelease = Join-Path -Path "apps\desktop-slint\target\release" -ChildPath "ap-desktop-slint.exe"
if (-not (Test-Path -LiteralPath $releaseExe) -and (Test-Path -LiteralPath $slintRelease)) {
    Copy-Item -LiteralPath $slintRelease -Destination $releaseExe
}
if (Test-Path -LiteralPath $releaseExe) {
    $python = Join-Path -Path (Get-Location) -ChildPath ".venv\Scripts\python.exe"
    if (-not (Test-Path -LiteralPath $python)) {
        $pythonCmd = Get-Command python -ErrorAction SilentlyContinue
        if (-not $pythonCmd) {
            Write-Host "Python was not found. SHA-256 sidecar was not written." -ForegroundColor Red
            $allPassed = $false
            $python = $null
        } else {
            $python = $pythonCmd.Source
        }
    }
    if ($python) {
        $sumsFile = Join-Path -Path "dist" -ChildPath "SHA256SUMS.txt"
        & $python "scripts\write_sha256_sidecar.py" $releaseExe --also-sums $sumsFile
        if ($LASTEXITCODE -ne 0) {
            Write-Host "SHA-256 sidecar writer failed." -ForegroundColor Red
            $allPassed = $false
        } else {
            $sidecarPath = Join-Path -Path "dist" -ChildPath ($releaseFileName + ".sha256")
            $sidecarBytes = [System.IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $sidecarPath).Path)
            $sumsBytes = [System.IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $sumsFile).Path)
            $sidecarOk = (Test-Sha256SidecarBytes -Bytes $sidecarBytes -Basename $releaseFileName)
            $sumsOk = (Test-Sha256SidecarBytes -Bytes $sumsBytes -Basename $releaseFileName)
            if ($sidecarOk -and $sumsOk) {
                Write-Host "Wrote dist\${releaseFileName}.sha256 and dist\SHA256SUMS.txt" -ForegroundColor Green
            } else {
                Write-Host "SHA-256 sidecar is not UTF-8 LF without a BOM." -ForegroundColor Red
                $allPassed = $false
            }
        }
    }
} else {
    Write-Host "Windows x64 executable missing: dist\$releaseFileName" -ForegroundColor Red
    $allPassed = $false
}

Write-Host "==========================================================" -ForegroundColor Cyan
if ($allPassed) {
    Write-Host "  Build completed successfully! Binaries located in ./dist" -ForegroundColor Green
} else {
    Write-Host "  Build completed with missing outputs. Please check errors." -ForegroundColor Red
}
Write-Host "==========================================================" -ForegroundColor Cyan
if (-not $allPassed) {
    Exit 1
}
