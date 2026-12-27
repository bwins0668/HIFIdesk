param(
    [string]$TargetExe,
    [string]$ShortcutName
)

$ErrorActionPreference = "Stop"

$ProjectRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($TargetExe)) {
    $TargetExe = Join-Path $ProjectRoot "dist-portable\HiResDesk-Portable.exe"
}
$TargetExe = [System.IO.Path]::GetFullPath($TargetExe)

if (-not (Test-Path -LiteralPath $TargetExe -PathType Leaf)) {
    throw "Target executable not found: $TargetExe"
}

$LatestSuffix = -join ([char[]]@(0x6700, 0x65B0, 0x7248))
if ([string]::IsNullOrWhiteSpace($ShortcutName)) {
    $ShortcutName = "HiResDesk $LatestSuffix.lnk"
}

$desktopCandidates = @()
$sfDesktopDir = [Environment]::GetFolderPath([Environment+SpecialFolder]::DesktopDirectory)
if (-not [string]::IsNullOrWhiteSpace($sfDesktopDir)) { $desktopCandidates += $sfDesktopDir }

$sfDesktop = [Environment]::GetFolderPath('Desktop')
if (-not [string]::IsNullOrWhiteSpace($sfDesktop)) { $desktopCandidates += $sfDesktop }

try {
    $regDesktop = (Get-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders" -Name Desktop -ErrorAction SilentlyContinue).Desktop
    if (-not [string]::IsNullOrWhiteSpace($regDesktop)) {
        $desktopCandidates += [Environment]::ExpandEnvironmentVariables($regDesktop)
    }
} catch {
}

if (-not [string]::IsNullOrWhiteSpace($env:OneDrive)) {
    $desktopCandidates += (Join-Path $env:OneDrive "Desktop")
}
if (-not [string]::IsNullOrWhiteSpace($env:USERPROFILE)) {
    $desktopCandidates += (Join-Path $env:USERPROFILE "Desktop")
}

$DesktopDir = $null
foreach ($candidate in $desktopCandidates) {
    if (-not [string]::IsNullOrWhiteSpace($candidate) -and (Test-Path -LiteralPath $candidate -PathType Container)) {
        $DesktopDir = $candidate
        break
    }
}
if ([string]::IsNullOrWhiteSpace($DesktopDir)) {
    throw "Desktop directory not found from candidates: $($desktopCandidates -join '; ')"
}

$IconFile = Join-Path $ProjectRoot "src-tauri\icons\icon.ico"
$ShortcutPath = Join-Path $DesktopDir $ShortcutName

# Clean up any duplicate legacy shortcut names on Desktop so only one canonical shortcut exists
foreach ($legacyName in @("HiResDesk.lnk", "HiResDesk-Portable.lnk", "HiResDesk Portable.lnk")) {
    if ($legacyName -ne $ShortcutName) {
        $legacyPath = Join-Path $DesktopDir $legacyName
        if (Test-Path -LiteralPath $legacyPath -PathType Leaf) {
            Remove-Item -LiteralPath $legacyPath -Force
            Write-Host "Removed duplicate legacy shortcut: $legacyPath"
        }
    }
}

$timestamp = Get-Date -Format "yyyy-MM-dd HH:mm"

$wsh = New-Object -ComObject WScript.Shell
$shortcut = $null
try {
    $shortcut = $wsh.CreateShortcut($ShortcutPath)
    $shortcut.TargetPath = $TargetExe
    $shortcut.WorkingDirectory = Split-Path -Parent $TargetExe
    if (Test-Path -LiteralPath $IconFile -PathType Leaf) {
        $shortcut.IconLocation = "$IconFile,0"
    } else {
        $shortcut.IconLocation = "$TargetExe,0"
    }
    $shortcut.WindowStyle = 1
    $shortcut.Description = "HiResDesk $LatestSuffix - Hi-Res Lossless Audio Desktop Client ($timestamp)"
    $shortcut.Save()

    Write-Host "Desktop shortcut updated : $ShortcutPath"
    Write-Host "  TargetPath             : $($shortcut.TargetPath)"
    Write-Host "  WorkingDirectory       : $($shortcut.WorkingDirectory)"
    Write-Host "  IconLocation           : $($shortcut.IconLocation)"
    Write-Host "  Description            : $($shortcut.Description)"
} finally {
    if ($null -ne $shortcut) {
        [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($shortcut)
    }
    if ($null -ne $wsh) {
        [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($wsh)
    }
}
