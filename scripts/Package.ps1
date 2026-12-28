#Requires -Version 7.0
param([Parameter(Mandatory)][string]$Version)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$releaseDir = Join-Path $repoRoot 'release'

if (-not $IsWindows -or $env:PROCESSOR_ARCHITECTURE -ne 'AMD64') {
    throw 'Package.ps1 requires Windows x64.'
}
if ($Version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+$') {
    throw "Version '$Version' must be in X.Y.Z form."
}
$manifest = Join-Path $repoRoot 'Cargo.toml'
$metadata = cargo metadata --no-deps --format-version 1 --locked --manifest-path $manifest
if ($LASTEXITCODE -ne 0) { throw 'Could not read Cargo.toml.' }
$package = ($metadata | ConvertFrom-Json).packages[0]
if ($package.version -ne $Version) {
    throw "Version '$Version' does not match Cargo.toml version '$($package.version)'."
}

# ISCC: PATH first, then the standard Program Files installs.
$iscc = $null
foreach ($name in @('iscc.exe', 'iscc')) {
    $cmd = Get-Command -Name $name -ErrorAction SilentlyContinue
    if ($cmd) {
        $iscc = $cmd.Source
        break
    }
}
if (-not $iscc) {
    foreach ($candidate in @(
        "${env:ProgramFiles}\Inno Setup 6\ISCC.exe"
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
        "${env:LOCALAPPDATA}\Programs\Inno Setup 6\ISCC.exe"
    )) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            $iscc = $candidate
            break
        }
    }
}
if (-not $iscc) {
    throw 'ISCC.exe not found on PATH or in Program Files (Inno Setup 6).'
}

New-Item -ItemType Directory -Force -Path $releaseDir | Out-Null

$setupName = "ClipChopper-RS-$Version-Setup.exe"
$portableName = "ClipChopper-RS-$Version-Portable.zip"
$sumsName = 'SHA256SUMS.txt'
$setupPath = Join-Path $releaseDir $setupName
$portablePath = Join-Path $releaseDir $portableName
$sumsPath = Join-Path $releaseDir $sumsName

& (Join-Path $PSScriptRoot 'Get-FFmpeg.ps1')

# Never glob dist/: it may also contain local settings and history.
$files = @(
    'target\release\clip-chopper-rs.exe'
    'dist\ffmpeg.exe'
    'dist\ffprobe.exe'
    'dist\ffmpeg-LICENSE.txt'
    'LICENSE'
    'THIRD_PARTY_NOTICES.md'
) | ForEach-Object { Join-Path $repoRoot $_ }
foreach ($file in $files) {
    if ((Get-Item -LiteralPath $file).Length -eq 0) { throw "Empty file: $file" }
}

& $iscc "-DMyAppVersion=$Version" (Join-Path $repoRoot 'installer.iss')
if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE." }
Compress-Archive -LiteralPath $files -DestinationPath $portablePath -Force

@(
    "$((Get-FileHash -LiteralPath $setupPath -Algorithm SHA256).Hash)  $setupName"
    "$((Get-FileHash -LiteralPath $portablePath -Algorithm SHA256).Hash)  $portableName"
) | Set-Content -LiteralPath $sumsPath -Encoding utf8
