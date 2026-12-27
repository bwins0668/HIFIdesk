<#
.SYNOPSIS
  Build single-file portable Windows executable `HiResDesk-Portable.exe`.

.DESCRIPTION
  1. Builds the release Tauri desktop app (`hires-desk.exe`) unless -SkipTauriBuild is passed.
  2. Compiles the lightweight self-extracting Rust stub (`launcher/target/release/hires-desk-launcher.exe`).
  3. Packs `hires-desk.exe` + `resources/{7z.exe,7z.dll,libmpv-2.dll,site_rules.json}` into a DEFLATE zip payload.
  4. Appends the payload + 64-byte binary footer (`HRDSKPK1` + u64 len + 32-byte SHA-256 + 16-byte version)
     to produce `dist-portable\HiResDesk-Portable.exe`.
#>
param(
    [switch]$SkipTauriBuild,
    [switch]$SkipDesktopShortcut,
    [string]$Version = "1.0.0"
)

$ErrorActionPreference = "Stop"
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"

$ProjectRoot = Split-Path -Parent $PSScriptRoot
$TauriDir = Join-Path $ProjectRoot "src-tauri"
$LauncherDir = Join-Path $ProjectRoot "launcher"
$OutDir = Join-Path $ProjectRoot "dist-portable"
$OutExe = Join-Path $OutDir "HiResDesk-Portable.exe"

Write-Host "=== [1/5] Preparing HiResDesk release binary ==="
if (-not $SkipTauriBuild) {
    Push-Location $ProjectRoot
    try {
        npm run build
        if ($LASTEXITCODE -ne 0) {
            throw "Frontend build failed with exit code $LASTEXITCODE"
        }
        Push-Location $TauriDir
        try {
            cargo build --release --features custom-protocol
            if ($LASTEXITCODE -ne 0) {
                throw "Tauri release build failed with exit code $LASTEXITCODE"
            }
        } finally {
            Pop-Location
        }
    } finally {
        Pop-Location
    }
}

$AppExe = Join-Path $TauriDir "target\release\hires-desk.exe"
$ResDir = Join-Path $TauriDir "resources"
$RequiredFiles = @(
    @{ Src = $AppExe;                                 Rel = "hires-desk.exe" },
    @{ Src = (Join-Path $ResDir "7z.exe");            Rel = "resources/7z.exe" },
    @{ Src = (Join-Path $ResDir "7z.dll");            Rel = "resources/7z.dll" },
    @{ Src = (Join-Path $ResDir "libmpv-2.dll");      Rel = "resources/libmpv-2.dll" },
    @{ Src = (Join-Path $ResDir "site_rules.json");   Rel = "resources/site_rules.json" }
)

foreach ($item in $RequiredFiles) {
    if (-not (Test-Path $item.Src)) {
        throw "Missing required portable payload file: $($item.Src)"
    }
}

Write-Host "=== [2/5] Building portable launcher stub ==="
Push-Location $LauncherDir
try {
    cargo build --release
    if ($LASTEXITCODE -ne 0) {
        throw "Launcher stub build failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}
$StubExe = Join-Path $LauncherDir "target\release\hires-desk-launcher.exe"
if (-not (Test-Path $StubExe)) {
    throw "Launcher stub not found at $StubExe"
}

Write-Host "=== [3/5] Packing compressed runtime payload ==="
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$PayloadZip = Join-Path $OutDir "runtime-payload.zip"
if (Test-Path $PayloadZip) { Remove-Item $PayloadZip -Force }

$packScript = @"
import hashlib, os, struct, zipfile

out_zip = r'$PayloadZip'
stub_exe = r'$StubExe'
out_exe = r'$OutExe'
version = '$Version'
files = [
    (r'$AppExe', 'hires-desk.exe'),
    (r'$(Join-Path $ResDir "7z.exe")', 'resources/7z.exe'),
    (r'$(Join-Path $ResDir "7z.dll")', 'resources/7z.dll'),
    (r'$(Join-Path $ResDir "libmpv-2.dll")', 'resources/libmpv-2.dll'),
    (r'$(Join-Path $ResDir "site_rules.json")', 'resources/site_rules.json'),
]

with zipfile.ZipFile(out_zip, 'w', compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
    for src, arcname in files:
        print(f'  + {arcname} ({os.path.getsize(src):,} bytes)')
        zf.write(src, arcname=arcname)

with open(out_zip, 'rb') as f:
    payload_bytes = f.read()

sha256 = hashlib.sha256(payload_bytes).digest()
ver_bytes = version.encode('utf-8')[:16].ljust(16, b'\x00')
footer = b'HRDSKPK1' + struct.pack('<Q', len(payload_bytes)) + sha256 + ver_bytes
assert len(footer) == 64

with open(stub_exe, 'rb') as f:
    stub_bytes = f.read()

tmp_exe = out_exe + '.tmp'
with open(tmp_exe, 'wb') as f:
    f.write(stub_bytes)
    f.write(payload_bytes)
    f.write(footer)
os.replace(tmp_exe, out_exe)

print(f'Payload zip : {len(payload_bytes):,} bytes (SHA-256: {sha256.hex()[:16]}...)')
print(f'Portable EXE: {out_exe} ({os.path.getsize(out_exe):,} bytes)')
"@

python -c $packScript
if ($LASTEXITCODE -ne 0) {
    throw "Portable payload packing failed with exit code $LASTEXITCODE"
}
Remove-Item $PayloadZip -Force -ErrorAction SilentlyContinue

Write-Host "=== [4/5] Portable binary ready: $OutExe ==="

if (-not $SkipDesktopShortcut) {
    Write-Host "=== [5/5] Refreshing Desktop shortcut ==="
    $ShortcutScript = Join-Path $PSScriptRoot "update-desktop-shortcut.ps1"
    if (Test-Path -LiteralPath $ShortcutScript -PathType Leaf) {
        & $ShortcutScript -TargetExe $OutExe
    } else {
        throw "Shortcut update script not found: $ShortcutScript"
    }
} else {
    Write-Host "=== [5/5] Skipped Desktop shortcut update (-SkipDesktopShortcut) ==="
}
